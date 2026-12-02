/* BAKA workspace client. No framework, no build step, no network calls
   beyond the local engine. */
(function () {
  "use strict";

  var $ = function (id) { return document.getElementById(id); };

  var KEYWORDS = new Set(("and break do else elseif end false for function goto if in " +
    "local nil not or repeat return then true until while continue type export typeof").split(" "));
  var GLOBALS = new Set(("print warn error assert pcall xpcall select type typeof tostring tonumber " +
    "pairs ipairs next rawget rawset rawequal rawlen setmetatable getmetatable unpack require " +
    "loadstring load getfenv setfenv collectgarbage game workspace script shared tick task " +
    "Instance Vector3 Vector2 CFrame Color3 UDim UDim2 Enum math string table os io coroutine " +
    "utf8 bit32 debug buffer vector").split(" "));

  var state = {
    running: false,
    tab: "code",
    jobId: null,
    es: null,
    poll: null,
    report: null,
    analysis: null,
    verification: null,
    lastKind: null,
    sourceLines: 0,
    input: "",
    health: null,
    rename: null,
    renameBase: "",
    renaming: false,
    desktop: false,
    maximized: false,
    aiModels: {},
    progressStart: 0,
    progressEta: null,
    trace: null,
    dynamic: []
  };

  var els = {
    source: $("source"),
    gutter: $("gutter"),
    code: $("code"),
    codeBody: $("code-body"),
    codeGutter: $("code-gutter"),
    inputMeta: $("input-meta"),
    filename: $("filename"),
    fileGroup: $("file-group"),
    langBadge: $("lang-badge"),
    progress: $("progress"),
    progressBar: $("progress-bar"),
    progressText: $("progress-text"),
    statusText: $("status-text"),
    statusDot: $("status-dot"),
    railDot: $("rail-dot"),
    railStatus: $("rail-status"),
    statTotal: $("stat-total"),
    statChanges: $("stat-changes"),
    statIn: $("stat-in"),
    statOut: $("stat-out"),
    diagList: $("diag-list"),
    diagEmpty: $("diag-empty"),
    countDiag: $("count-diagnostics"),
    codeEmpty: $("code-empty"),
    analysisEmpty: $("analysis-empty"),
    analysisBody: $("analysis-body"),
    verifyEmpty: $("verify-empty"),
    verifyBody: $("verify-body"),
    diffEmpty: $("diff-empty"),
    diffBody: $("diff-body"),
    renameEmpty: $("rename-empty"),
    renameBody: $("rename-body"),
    renameMeta: $("rename-meta"),
    renameChanges: $("rename-changes"),
    renameCodeBody: $("rename-code-body"),
    renameGutter: $("rename-gutter"),
    renameDiff: $("rename-diff"),
    renameDiffEmpty: $("rename-diff-empty"),
    runtimeEmpty: $("runtime-empty"),
    runtimeBody: $("runtime-body"),
    runtimeSub: $("runtime-sub"),
    countRuntime: $("count-runtime"),
    toast: $("toast")
  };

  /* ---------- formatting ---------- */

  function fmtBytes(n) {
    if (typeof n !== "number" || !isFinite(n)) return "—";
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(n < 10240 ? 1 : 0) + " KB";
    return (n / (1024 * 1024)).toFixed(1) + " MB";
  }

  function fmtMs(n) {
    if (typeof n !== "number" || !isFinite(n)) return "—";
    if (n < 1) return "<1 ms";
    if (n < 1000) return Math.round(n) + " ms";
    return (n / 1000).toFixed(2) + " s";
  }

  function fmtNum(n) {
    if (typeof n !== "number" || !isFinite(n)) return "—";
    return String(Math.round(n));
  }

  function escapeHtml(s) {
    return s.replace(/[&<>"']/g, function (c) {
      if (c === "&") return "&amp;";
      if (c === "<") return "&lt;";
      if (c === ">") return "&gt;";
      if (c === '"') return "&quot;";
      return "&#39;";
    });
  }

  function span(cls, text) {
    return '<span class="tok-' + cls + '">' + escapeHtml(text) + "</span>";
  }

  function toast(message, isError) {
    els.toast.textContent = message;
    els.toast.classList.toggle("error", !!isError);
    els.toast.classList.add("show");
    clearTimeout(toast._timer);
    toast._timer = setTimeout(function () { els.toast.classList.remove("show"); }, 4200);
  }

  /* ---------- syntax highlighting ---------- */

  function highlight(code) {
    var out = "";
    var i = 0;
    var n = code.length;
    while (i < n) {
      var c = code[i];

      if (c === "-" && code[i + 1] === "-") {
        var longComment = /^--\[(=*)\[/.exec(code.slice(i));
        if (longComment) {
          var close = "]" + longComment[1] + "]";
          var end = code.indexOf(close, i + longComment[0].length);
          end = end === -1 ? n : end + close.length;
          out += span("com", code.slice(i, end));
          i = end;
          continue;
        }
        var nl = code.indexOf("\n", i);
        if (nl === -1) nl = n;
        out += span("com", code.slice(i, nl));
        i = nl;
        continue;
      }

      if (c === "[") {
        var longStr = /^\[(=*)\[/.exec(code.slice(i));
        if (longStr) {
          var closeStr = "]" + longStr[1] + "]";
          var endStr = code.indexOf(closeStr, i + longStr[0].length);
          endStr = endStr === -1 ? n : endStr + closeStr.length;
          out += span("str", code.slice(i, endStr));
          i = endStr;
          continue;
        }
      }

      if (c === '"' || c === "'") {
        var q = c;
        var j = i + 1;
        while (j < n) {
          if (code[j] === "\\") { j += 2; continue; }
          if (code[j] === q) { j += 1; break; }
          if (code[j] === "\n") break;
          j += 1;
        }
        out += span("str", code.slice(i, j));
        i = j;
        continue;
      }

      if (c >= "0" && c <= "9") {
        var m = /^0[xX][0-9a-fA-F]+|^[0-9]+\.?[0-9]*(?:[eE][+-]?[0-9]+)?|^\.[0-9]+/.exec(code.slice(i));
        var lit = m ? m[0] : c;
        out += span("num", lit);
        i += lit.length;
        continue;
      }

      if (/[A-Za-z_]/.test(c)) {
        var k = i;
        while (k < n && /[A-Za-z0-9_]/.test(code[k])) k += 1;
        var word = code.slice(i, k);
        var rest = code.slice(k, k + 12);
        if (KEYWORDS.has(word)) out += span("kw", word);
        else if (/^\s*\(/.test(rest)) out += span("fn", word);
        else if (GLOBALS.has(word)) out += span("glob", word);
        else out += escapeHtml(word);
        i = k;
        continue;
      }

      if ("+-*/%^#=<>~&|".indexOf(c) !== -1) {
        out += span("op", c);
        i += 1;
        continue;
      }

      out += escapeHtml(c);
      i += 1;
    }
    return out;
  }

  /* ---------- editor plumbing ---------- */

  function gutterText(count) {
    var out = "";
    for (var i = 1; i <= count; i += 1) out += i + "\n";
    return out;
  }

  function refreshSourceMeta() {
    var text = els.source.value;
    var lines = text.length ? text.split("\n").length : 0;
    els.sourceLines = lines;
    els.inputMeta.textContent = fmtBytes(new Blob([text]).size) + " · " + lines + " lines";
    els.gutter.textContent = gutterText(lines);
    els.gutter.scrollTop = els.source.scrollTop;
  }

  function loadDroppedFile(file) {
    if (!file) return;
    if (file.size > 8 * 1024 * 1024) {
      toast("That file is larger than 8 MB; paste it or use Load URL.", true);
      return;
    }
    var reader = new FileReader();
    reader.onload = function () {
      els.source.value = String(reader.result || "");
      if (file.name) els.filename.value = file.name;
      refreshSourceMeta();
      toast("Loaded " + (file.name || "the dropped text") + " · " + fmtBytes(file.size));
    };
    reader.onerror = function () { toast("The browser could not read that file.", true); };
    reader.readAsText(file);
  }

  function setCode(text) {
    els.codeBody.innerHTML = highlight(text);
    var lines = text.length ? text.split("\n").length : 0;
    els.codeGutter.textContent = gutterText(lines);
    els.codeEmpty.style.display = text ? "none" : "flex";
    els.code.parentElement.style.display = text ? "grid" : "none";
    if (text) {
      els.code.parentElement.classList.remove("reveal");
      void els.code.parentElement.offsetWidth;
      els.code.parentElement.classList.add("reveal");
    }
  }

  function setRenameCode(text) {
    els.renameCodeBody.innerHTML = highlight(text);
    var lines = text.length ? text.split("\n").length : 0;
    els.renameGutter.textContent = gutterText(lines);
  }

  /* ---------- diff ---------- */

  // Longest-common-subsequence line diff. The matrix is bounded: beyond the
  // cap a line diff would cost more than the rest of the page, so the view
  // reports that honestly instead of freezing the tab.
  function diffRows(a, b) {
    var n = a.length;
    var m = b.length;
    if (n * m > 1200000) return { tooLarge: true, added: 0, removed: 0 };
    var stride = m + 1;
    var dp = new Int32Array((n + 1) * stride);
    for (var i = n - 1; i >= 0; i -= 1) {
      for (var j = m - 1; j >= 0; j -= 1) {
        dp[i * stride + j] = a[i] === b[j]
          ? dp[(i + 1) * stride + (j + 1)] + 1
          : Math.max(dp[(i + 1) * stride + j], dp[i * stride + (j + 1)]);
      }
    }
    var rows = [];
    var added = 0;
    var removed = 0;
    i = 0;
    j = 0;
    while (i < n && j < m) {
      if (a[i] === b[j]) {
        rows.push({ type: "same", old: i + 1, now: j + 1, text: a[i] });
        i += 1;
        j += 1;
      } else if (dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
        rows.push({ type: "del", old: i + 1, now: null, text: a[i] });
        removed += 1;
        i += 1;
      } else {
        rows.push({ type: "add", old: null, now: j + 1, text: b[j] });
        added += 1;
        j += 1;
      }
    }
    while (i < n) {
      rows.push({ type: "del", old: i + 1, now: null, text: a[i] });
      removed += 1;
      i += 1;
    }
    while (j < m) {
      rows.push({ type: "add", old: null, now: j + 1, text: b[j] });
      added += 1;
      j += 1;
    }
    return { rows: rows, added: added, removed: removed };
  }

  function splitLines(text) {
    var lines = (text || "").split("\n");
    if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
    return lines;
  }

  function renderDiff(before, after, container, empty) {
    container = container || els.diffBody;
    empty = empty || els.diffEmpty;
    container = container || els.diffBody;
    var oldLines = splitLines(before);
    var newLines = splitLines(after);
    container.innerHTML = "";
    if (!before && !after) {
      empty.style.display = "flex";
      return;
    }
    var result = diffRows(oldLines, newLines);
    if (result.tooLarge) {
      empty.style.display = "none";
      var note = document.createElement("div");
      note.className = "diff-summary";
      note.textContent = "The input and the output are too large for a line-by-line diff ("
        + oldLines.length + " × " + newLines.length + " lines).";
      container.appendChild(note);
      return;
    }
    if (result.added === 0 && result.removed === 0) {
      empty.style.display = "flex";
      return;
    }
    empty.style.display = "none";

    var summary = document.createElement("div");
    summary.className = "diff-summary";
    var addedEl = document.createElement("span");
    addedEl.innerHTML = "<b>+" + result.added + "</b> added";
    var removedEl = document.createElement("span");
    removedEl.innerHTML = "<b>−" + result.removed + "</b> removed";
    var sameEl = document.createElement("span");
    sameEl.innerHTML = "<b>" + (oldLines.length - result.removed) + "</b> unchanged";
    summary.appendChild(addedEl);
    summary.appendChild(removedEl);
    summary.appendChild(sameEl);
    container.appendChild(summary);

    var rows = result.rows;
    var index = 0;
    while (index < rows.length) {
      var row = rows[index];
      if (row.type === "same") {
        var end = index;
        while (end < rows.length && rows[end].type === "same") end += 1;
        var run = end - index;
        if (run > 8) {
          appendDiffRow(rows[index], container);
          appendDiffRow(rows[index + 1], container);
          appendDiffGap(run - 4, container);
          appendDiffRow(rows[end - 2], container);
          appendDiffRow(rows[end - 1], container);
        } else {
          for (var k = index; k < end; k += 1) appendDiffRow(rows[k], container);
        }
        index = end;
        continue;
      }
      appendDiffRow(row, container);
      index += 1;
    }
  }

  function appendDiffGap(count, container) {
    var gap = document.createElement("div");
    gap.className = "diff-row gap";
    var line = document.createElement("div");
    line.className = "line";
    line.textContent = "⋯ " + count + " unchanged line" + (count === 1 ? "" : "s");
    gap.appendChild(document.createElement("div"));
    gap.appendChild(document.createElement("div"));
    gap.appendChild(document.createElement("div"));
    gap.appendChild(line);
    container.appendChild(gap);
  }

  function appendDiffRow(row, container) {
    var el = document.createElement("div");
    el.className = "diff-row " + row.type + (row.old ? " jump" : "");
    var oldNo = document.createElement("div");
    oldNo.className = "n";
    oldNo.textContent = row.old ? String(row.old) : "";
    var newNo = document.createElement("div");
    newNo.className = "n";
    newNo.textContent = row.now ? String(row.now) : "";
    var sign = document.createElement("div");
    sign.className = "sign";
    sign.textContent = row.type === "add" ? "+" : (row.type === "del" ? "−" : " ");
    var line = document.createElement("div");
    line.className = "line";
    line.textContent = row.text === "" ? " " : row.text;
    el.appendChild(oldNo);
    el.appendChild(newNo);
    el.appendChild(sign);
    el.appendChild(line);
    if (row.old && container === els.diffBody) {
      el.title = "Show input line " + row.old;
      el.addEventListener("click", function () {
        jumpTo(row.old, 1);
      });
    }
    container.appendChild(el);
  }

  function jumpTo(line, column) {
    var text = els.source.value;
    var offset = 0;
    var current = 1;
    while (current < line && offset < text.length) {
      var nl = text.indexOf("\n", offset);
      if (nl === -1) { offset = text.length; break; }
      offset = nl + 1;
      current += 1;
    }
    offset += Math.max(0, (column || 1) - 1);
    els.source.focus();
    els.source.setSelectionRange(offset, offset + 1);
    var lineHeight = 20;
    els.source.scrollTop = Math.max(0, (line - 3) * lineHeight);
    els.gutter.scrollTop = els.source.scrollTop;
  }

  /* ---------- tabs ---------- */

  function showTab(name) {
    state.tab = name;
    var tabs = document.querySelectorAll(".tab");
    for (var i = 0; i < tabs.length; i += 1) {
      tabs[i].classList.toggle("active", tabs[i].getAttribute("data-tab") === name);
    }
    var views = document.querySelectorAll(".view");
    for (var j = 0; j < views.length; j += 1) {
      views[j].classList.toggle("active", views[j].id === "view-" + name);
    }
    placeInk();
    stagger($("view-" + name));
    if (name === "rename") maybeStartRename();
  }

  /* ---------- status ---------- */

  function setRunning(running, label) {
    state.running = running;
    if (running) setVerdict("running", "Working…", "Running the engine.");
    $("btn-run").disabled = running;
    $("btn-analyze").disabled = running;
    els.progress.classList.toggle("working", running);
    els.railDot.className = "dot" + (running ? " live" : "");
    els.statusDot.className = "dot" + (running ? " live" : "");
    if (running) {
      state.progressStart = performance.now();
      state.progressEta = null;
      els.progressText.hidden = false;
      els.progressText.textContent = "0% · estimating";
      els.progressBar.style.width = "2%";
      els.railStatus.textContent = label || "working";
      els.statusText.textContent = label || "Working…";
    } else {
      state.progressStart = 0;
      state.progressEta = null;
    }
  }

  function fmtEta(seconds) {
    if (!isFinite(seconds) || seconds < 1) return "<1 s";
    if (seconds < 60) return Math.max(1, Math.round(seconds)) + " s";
    var minutes = Math.floor(seconds / 60);
    var rest = Math.round(seconds % 60);
    return minutes + "m " + (rest < 10 ? "0" : "") + rest + "s";
  }

  function setProgress(event) {
    var fraction = Math.max(0, Math.min(1, event.fraction || 0));
    var pct = fraction * 100;
    if (!state.progressStart) {
      state.progressStart = performance.now();
      els.progressText.hidden = false;
    }
    els.progressBar.style.width = pct.toFixed(1) + "%";
    // A stage boundary is a real measurement, so the remaining time is the
    // elapsed time scaled by the work already proven complete. The estimate is
    // smoothed because stage boundaries arrive in jumps.
    var eta = state.progressEta;
    if (fraction >= 0.02 && fraction < 1) {
      var elapsed = (performance.now() - state.progressStart) / 1000;
      var raw = elapsed * (1 - fraction) / fraction;
      eta = eta == null ? raw : eta * 0.6 + raw * 0.4;
      state.progressEta = eta;
    }
    var label = Math.round(pct) + "%";
    if (fraction >= 1) label = "done";
    else if (eta != null) label += " · ~" + fmtEta(eta) + " left";
    else label += " · estimating";
    els.progressText.textContent = label;
    els.statusText.textContent = event.stage + " · " + event.detail;
    els.railStatus.textContent = event.stage;
  }

  function finishStatus(text, cls) {
    els.progress.classList.remove("working");
    els.progressBar.style.width = "0%";
    els.progressText.hidden = true;
    els.progressText.textContent = "";
    state.progressStart = 0;
    state.progressEta = null;
    els.statusText.textContent = text;
    els.railStatus.textContent = text.toLowerCase();
    els.railDot.className = "dot " + (cls || "");
    els.statusDot.className = "dot " + (cls || "");
  }

  /* ---------- api ---------- */

  function apiError(data, status) {
    if (data && data.error && data.error.message) return data.error.message;
    if (data && data.message) return data.message;
    return "request failed (HTTP " + status + ")";
  }

  async function api(path, body) {
    var res = await fetch("/api/v1" + path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body || {})
    });
    var data = null;
    try { data = await res.json(); } catch (e) { data = null; }
    if (!res.ok) throw new Error(apiError(data, res.status));
    return data;
  }

  async function apiGet(path) {
    var res = await fetch("/api/v1" + path);
    var data = null;
    try { data = await res.json(); } catch (e) { data = null; }
    if (!res.ok) throw new Error(apiError(data, res.status));
    return data;
  }

  function collectOptions() {
    return {
      mode: $("opt-mode").value,
      dialect: $("opt-dialect").value,
      verify: $("opt-verify").checked,
      differential: $("opt-differential").checked,
      analysis: $("opt-analysis").checked,
      evaluate_calls: $("opt-evaluate").checked,
      closed_prefix: $("opt-prefix").checked,
      inline: $("opt-inline").checked,
      unroll: $("opt-unroll").checked,
      whole_program: $("opt-whole").checked,
      indent: Number($("opt-indent").value) || 2,
      max_rounds: Math.max(1, Math.min(64, Number($("opt-rounds").value) || 16))
    };
  }

  /* ---------- jobs ---------- */

  async function startJob(kind) {
    if (state.running) return;
    var source = els.source.value;
    if (!source.trim()) { toast("Paste a script first.", true); return; }
    state.input = source;
    state.trace = null;
    setRunning(true, kind === "analyze" ? "analyzing" : "reconstructing");
    els.progressBar.style.width = "4%";
    state.lastKind = kind;
    try {
      var created = await api("/jobs", {
        kind: kind,
        source: source,
        filename: els.filename.value,
        options: collectOptions()
      });
      state.jobId = created.id;
      subscribe(created.id, kind);
    } catch (e) {
      fail(e.message);
    }
  }

  function subscribe(id, kind) {
    closeStreams();
    var es = new EventSource("/api/v1/jobs/" + encodeURIComponent(id) + "/events");
    state.es = es;
    es.addEventListener("progress", function (ev) {
      try { setProgress(JSON.parse(ev.data)); } catch (e) { /* ignore malformed frame */ }
    });
    es.addEventListener("result", function (ev) {
      var snapshot = null;
      try { snapshot = JSON.parse(ev.data); } catch (e) { snapshot = null; }
      closeStreams();
      if (snapshot) complete(snapshot, kind);
      else fail("the engine returned an unreadable result");
    });
    es.addEventListener("failed", function (ev) {
      var snapshot = null;
      try { snapshot = JSON.parse(ev.data); } catch (e) { snapshot = null; }
      closeStreams();
      fail(snapshot && snapshot.error ? snapshot.error : "the engine reported a failure");
    });
    es.onerror = function () {
      if (!state.running) return;
      es.close();
      state.es = null;
      pollJob(id, kind);
    };
  }

  function pollJob(id, kind) {
    if (state.poll) clearInterval(state.poll);
    state.poll = setInterval(async function () {
      try {
        var snapshot = await apiGet("/jobs/" + encodeURIComponent(id));
        if (snapshot.events && snapshot.events.length) {
          setProgress(snapshot.events[snapshot.events.length - 1]);
        }
        if (snapshot.state === "done") {
          clearInterval(state.poll);
          state.poll = null;
          complete(snapshot, kind);
        } else if (snapshot.state === "error") {
          clearInterval(state.poll);
          state.poll = null;
          fail(snapshot.error || "job failed");
        }
      } catch (e) {
        clearInterval(state.poll);
        state.poll = null;
        fail(e.message);
      }
    }, 350);
  }

  function closeStreams() {
    if (state.es) { state.es.close(); state.es = null; }
    if (state.poll) { clearInterval(state.poll); state.poll = null; }
  }

  function fail(message) {
    closeStreams();
    setVerdict("error", "Failed", message);
    setRunning(false);
    finishStatus("Failed — " + message, "warn");
    toast(message, true);
    els.progressBar.style.width = "0%";
  }

  function complete(snapshot, kind) {
    setRunning(false);
    if (snapshot.state === "error") { fail(snapshot.error || "job failed"); return; }
    if (kind === "analyze") {
      renderAnalysis(snapshot.result);
      finishStatus("Analysis complete", "ok");
      setVerdict("analysis", "Analyzed", "No rewrite was performed.");
      showTab("analysis");
      return;
    }
    renderReport(snapshot.result);
  }

  /* ---------- report rendering ---------- */

  var REDUCED = !!(window.matchMedia && matchMedia("(prefers-reduced-motion: reduce)").matches);

  function tween(el) {
    var text = el.textContent;
    var m = /^([−+]?)(\d+(?:\.\d+)?)(.*)$/.exec(text);
    if (!m || REDUCED) return;
    var to = parseFloat(m[2]);
    var dec = (m[2].split(".")[1] || "").length;
    var t0 = null;
    cancelAnimationFrame(el._raf);
    function step(ts) {
      if (t0 === null) t0 = ts;
      var p = Math.min(1, (ts - t0) / 750);
      var e = 1 - Math.pow(1 - p, 3);
      if (p < 1) { el.textContent = m[1] + (to * e).toFixed(dec) + m[3]; el._raf = requestAnimationFrame(step); }
      else el.textContent = text;
    }
    el._raf = requestAnimationFrame(step);
  }

  function stagger(view) {
    if (!view) return;
    var items = view.querySelectorAll(".diag,.metric,.section,.diff-row,.kv");
    for (var i = 0; i < items.length; i += 1) {
      if (i < 26) { items[i].style.setProperty("--i", i); items[i].classList.add("st"); }
      else items[i].classList.remove("st");
    }
  }

  function placeInk() {
    var a = document.querySelector(".tab.active");
    var ink = $("tab-ink");
    if (!a || !ink) return;
    ink.style.setProperty("--x", (a.offsetLeft + 10) + "px");
    ink.style.setProperty("--w", Math.max(0, a.offsetWidth - 20) + "px");
  }

  var VERDICTS = {
    verified: ["Verified", "Output reproduces the original's behaviour."],
    unverified: ["Unverified", "Verification was off or inconclusive."],
    rejected: ["Rejected", "Rewrite failed verification. Faithful reprint shown."],
    error: ["Error", "The script could not be processed."]
  };

  function setVerdict(state, title, sub) {
    $("result").setAttribute("data-state", state);
    $("verdict").textContent = title;
    $("verdict-sub").textContent = sub;
    $("stat-delta").textContent = "";
    var vb = $("verdict").parentNode;
    vb.classList.remove("swap");
    void vb.offsetWidth;
    vb.classList.add("swap");
  }

  function renderReport(report) {
    if (!report) { fail("empty report"); return; }
    state.report = report;
    state.verification = report.verification || null;

    setCode(report.code || "");
    renderDiff(state.input || "", report.code || "");
    els.langBadge.textContent = report.output_dialect || report.language || "lua";

    els.statTotal.textContent = fmtMs(report.timings ? report.timings.total_ms : null);
    els.statChanges.textContent = report.transform ? fmtNum(report.transform.total_changes) : "—";
    els.statIn.textContent = fmtBytes(report.input_bytes);
    els.statOut.textContent = fmtBytes(report.output_bytes);
    var vd = VERDICTS[report.status] || [capitalize(report.status || "unknown"), ""];
    setVerdict(VERDICTS[report.status] ? report.status : "unverified", vd[0], vd[1]);
    if (report.input_bytes > 0 && typeof report.output_bytes === "number") {
      var pct = Math.round((1 - report.output_bytes / report.input_bytes) * 100);
      $("stat-delta").textContent = (pct >= 0 ? "−" : "+") + Math.abs(pct) + "%";
      $("size-bar").style.width = Math.max(2, Math.min(100, report.output_bytes / report.input_bytes * 100)) + "%";
    }
    ["stat-in", "stat-out", "stat-changes", "stat-total", "stat-delta"].forEach(function (id) { tween($(id)); });
    setTimeout(placeInk, 0);

    renderDiagnostics(report.diagnostics);
    renderAnalysisFromReport(report);
    renderVerification(report.verification, report);
    renderRuntime(report, null);

    var status = report.status || "unknown";
    var cls = status === "verified" ? "ok" : (status === "unverified" ? "" : "warn");
    finishStatus(capitalize(status) + " · " + fmtMs(report.timings ? report.timings.total_ms : null), cls);
    if (report.status === "rejected") {
      toast("The rewrite failed verification. The faithful reprint is shown instead.", true);
    }
    if (status === "error") {
      showTab("diagnostics");
    }
  }

  function capitalize(s) { return s ? s.charAt(0).toUpperCase() + s.slice(1) : s; }

  function renderDiagnostics(bag) {
    var items = (bag && bag.items) ? bag.items : [];
    els.countDiag.textContent = items.length ? String(items.length) : "";
    els.diagList.innerHTML = "";
    if (!items.length) {
      els.diagEmpty.style.display = "flex";
      return;
    }
    els.diagEmpty.style.display = "none";
    items.forEach(function (d) {
      var row = document.createElement("div");
      row.className = "diag";

      var sev = document.createElement("span");
      sev.className = "sev " + (d.severity || "info");
      sev.textContent = d.severity || "info";
      row.appendChild(sev);

      var body = document.createElement("div");
      body.className = "diag-body";

      var head = document.createElement("div");
      head.className = "diag-head";

      var code = document.createElement("span");
      code.className = "diag-code";
      code.textContent = d.code || "";
      head.appendChild(code);

      if (typeof d.line === "number") {
        var pos = document.createElement("button");
        pos.className = "diag-pos";
        pos.textContent = d.line + (d.column ? ":" + d.column : "");
        pos.addEventListener("click", function () { jumpTo(d.line, d.column || 1); });
        head.appendChild(pos);
      }
      body.appendChild(head);

      var msg = document.createElement("div");
      msg.className = "diag-msg";
      msg.textContent = d.message || "";
      body.appendChild(msg);

      if (d.notes && d.notes.length) {
        var ul = document.createElement("ul");
        ul.className = "diag-notes";
        d.notes.forEach(function (note) {
          var li = document.createElement("li");
          li.textContent = note;
          ul.appendChild(li);
        });
        body.appendChild(ul);
      }

      row.appendChild(body);
      els.diagList.appendChild(row);
    });
  }

  function metric(label, value, small) {
    var box = document.createElement("div");
    box.className = "metric";
    var l = document.createElement("span");
    l.className = "label";
    l.textContent = label;
    var v = document.createElement("div");
    v.className = "metric-value" + (small ? " small" : "");
    v.textContent = value;
    box.appendChild(l);
    box.appendChild(v);
    return box;
  }

  function section(titleText) {
    var s = document.createElement("div");
    s.className = "section";
    var h = document.createElement("h3");
    h.textContent = titleText;
    s.appendChild(h);
    return s;
  }

  function renderAnalysisFromReport(report) {
    if (!report.metrics_before) {
      els.analysisEmpty.style.display = "flex";
      return;
    }
    var m = report.metrics_before;
    var after = report.metrics_after;
    els.analysisEmpty.style.display = "none";
    els.analysisBody.innerHTML = "";

    var metrics = document.createElement("div");
    metrics.className = "metrics";
    metrics.appendChild(metric("Functions", fmtNum(m.functions ? m.functions.length : 0)));
    metrics.appendChild(metric("Statements", fmtNum(m.statements)));
    metrics.appendChild(metric("Branches", fmtNum(m.branches)));
    metrics.appendChild(metric("Loops", fmtNum(m.loops)));
    metrics.appendChild(metric("Calls", fmtNum(m.calls)));
    metrics.appendChild(metric("Cyclomatic", fmtNum(m.cyclomatic)));
    metrics.appendChild(metric("Score", fmtNum(m.obfuscation_score) + "/100", true));
    if (after) {
      metrics.appendChild(metric("After", fmtNum(after.statements) + " stmts", true));
    }
    els.analysisBody.appendChild(metrics);

    if (report.transform && report.transform.total_changes > 0) {
      var t = section("Reconstruction");
      var kv = document.createElement("dl");
      kv.className = "kv";
      addKv(kv, "Changes", fmtNum(report.transform.total_changes));
      addKv(kv, "Rounds", fmtNum(report.transform.rounds));
      addKv(kv, "Dispatchers", fmtNum(report.transform.unflattened_dispatchers));
      addKv(kv, "Decoded calls", fmtNum(report.transform.evaluated_calls));
      addKv(kv, "Inlined sites", fmtNum(report.transform.inlined_sites));
      addKv(kv, "Removed", fmtNum(report.transform.removed_statements));
      addKv(kv, "Folded branches", fmtNum(report.transform.folded_branches));
      if (report.transform.evaluated_prefixes > 0) {
        addKv(kv, "Folded prefixes", fmtNum(report.transform.evaluated_prefixes));
      }
      if (report.transform.evaluated_programs > 0) {
        addKv(kv, "Evaluated programs", fmtNum(report.transform.evaluated_programs));
      }
      if (report.transform.passes && report.transform.passes.length) {
        var chips = document.createElement("div");
        chips.className = "chips";
        report.transform.passes.forEach(function (p) {
          var chip = document.createElement("span");
          chip.className = "chip";
          chip.textContent = p[0] + " ×" + p[1];
          chips.appendChild(chip);
        });
        var row = document.createElement("div");
        var l = document.createElement("span");
        l.className = "label";
        l.textContent = "passes";
        row.appendChild(l);
        row.appendChild(chips);
        kv.appendChild(row);
      }
      t.appendChild(kv);
      els.analysisBody.appendChild(t);
    }

    if (report.findings && report.findings.length) {
      var f = section("Findings");
      report.findings.forEach(function (finding) {
        var item = document.createElement("div");
        item.className = "finding";
        var sev = document.createElement("span");
        sev.className = "sev " + (finding.severity === "high" ? "error" : (finding.severity === "medium" ? "warning" : "info"));
        sev.textContent = finding.severity;
        item.appendChild(sev);
        var body = document.createElement("div");
        var title = document.createElement("div");
        title.className = "finding-title";
        title.textContent = finding.title;
        body.appendChild(title);
        var detail = document.createElement("div");
        detail.className = "finding-detail";
        detail.textContent = finding.detail;
        body.appendChild(detail);
        if (finding.evidence && finding.evidence.length) {
          var chips = document.createElement("div");
          chips.className = "chips";
          chips.style.marginTop = "6px";
          finding.evidence.slice(0, 12).forEach(function (e) {
            var chip = document.createElement("span");
            chip.className = "chip";
            chip.textContent = e;
            chips.appendChild(chip);
          });
          body.appendChild(chips);
        }
        item.appendChild(body);
        f.appendChild(item);
      });
      els.analysisBody.appendChild(f);
    }

    if (report.notes && report.notes.length) {
      var s = section("Notes");
      var ul = document.createElement("ul");
      ul.className = "note-list";
      report.notes.forEach(function (note) {
        var li = document.createElement("li");
        li.textContent = note;
        ul.appendChild(li);
      });
      s.appendChild(ul);
      els.analysisBody.appendChild(s);
    }
  }

  function addKv(dl, key, value) {
    var dt = document.createElement("dt");
    dt.textContent = key;
    var dd = document.createElement("dd");
    dd.textContent = value;
    dl.appendChild(dt);
    dl.appendChild(dd);
  }

  function appendLoadedRows(tbody, chunks, depth) {
    chunks.forEach(function (chunk) {
      var tr = document.createElement("tr");
      var label = document.createElement("td");
      label.className = "name";
      label.style.paddingLeft = (10 + depth * 16) + "px";
      label.textContent = depth === 0 ? "load" : "nested load";
      tr.appendChild(label);
      [String(chunk.bytes), chunk.line ? String(chunk.line) : "—",
       chunk.score + " / 100", String(chunk.capabilities ? chunk.capabilities.length : 0)].forEach(function (text, index) {
        var td = document.createElement("td");
        if (index >= 1) td.className = "num";
        td.textContent = text;
        if (index === 2 && chunk.level) td.title = "Risk level: " + chunk.level;
        tr.appendChild(td);
      });
      tbody.appendChild(tr);
      if (chunk.loaded && chunk.loaded.length) {
        appendLoadedRows(tbody, chunk.loaded, depth + 1);
      }
    });
  }

  function riskSection(risk) {
    if (!risk) return null;
    var s = section("Behavior");

    var head = document.createElement("div");
    head.className = "risk-head";
    var level = risk.level || "none";
    var score = document.createElement("div");
    score.className = "risk-score" + ((level === "high" || level === "critical") ? " hot" : "");
    score.textContent = String(risk.score == null ? "—" : risk.score);
    var meta = document.createElement("div");
    meta.className = "risk-meta";
    var title = document.createElement("div");
    title.className = "risk-level";
    title.textContent = capitalize(level) + " capability risk";
    var sub = document.createElement("div");
    sub.className = "risk-sub";
    sub.textContent = (risk.capabilities ? risk.capabilities.length : 0) + " capability reference(s) · "
      + (risk.endpoints ? risk.endpoints.length : 0) + " endpoint(s)";
    meta.appendChild(title);
    meta.appendChild(sub);
    head.appendChild(score);
    head.appendChild(meta);
    s.appendChild(head);

    if (risk.summary && risk.summary.length) {
      var summary = document.createElement("p");
      summary.className = "risk-summary";
      summary.textContent = risk.summary.join(" ");
      s.appendChild(summary);
    }

    if (risk.capabilities && risk.capabilities.length) {
      var wrap = document.createElement("div");
      wrap.className = "table-wrap";
      var table = document.createElement("table");
      table.innerHTML = "<thead><tr><th>Category</th><th>API</th><th>Severity</th><th>Line</th><th>Uses</th></tr></thead>";
      var tbody = document.createElement("tbody");
      risk.capabilities.forEach(function (cap) {
        var tr = document.createElement("tr");
        if (cap.detail) tr.title = cap.detail;
        [[cap.category, ""], [cap.api, "name"], [cap.severity, ""],
         [cap.line ? String(cap.line) : "—", "num"], [String(cap.count || 1), "num"]].forEach(function (pair) {
          var td = document.createElement("td");
          td.className = pair[1];
          td.textContent = pair[0];
          tr.appendChild(td);
        });
        tbody.appendChild(tr);
      });
      table.appendChild(tbody);
      wrap.appendChild(table);
      s.appendChild(wrap);
    }

    if (risk.endpoints && risk.endpoints.length) {
      var row = document.createElement("div");
      row.className = "chips";
      row.style.marginTop = "10px";
      risk.endpoints.slice(0, 40).forEach(function (ep) {
        var chip = document.createElement("span");
        chip.className = "chip";
        chip.textContent = ep.kind + " · " + ep.value + (ep.line ? " · line " + ep.line : "");
        row.appendChild(chip);
      });
      s.appendChild(row);
      if (risk.endpoints.length > 40) {
        var more = document.createElement("div");
        more.className = "risk-sub";
        more.textContent = "…and " + (risk.endpoints.length - 40) + " more endpoint(s).";
        s.appendChild(more);
      }
    }

    if (risk.loaded && risk.loaded.length) {
      var loadedTitle = document.createElement("div");
      loadedTitle.className = "risk-sub";
      loadedTitle.style.marginTop = "12px";
      loadedTitle.textContent = "Literal load/loadstring chunks";
      s.appendChild(loadedTitle);
      var loadedWrap = document.createElement("div");
      loadedWrap.className = "table-wrap";
      var loadedTable = document.createElement("table");
      loadedTable.innerHTML = "<thead><tr><th>Chunk</th><th>Bytes</th><th>Line</th><th>Risk</th><th>Capabilities</th></tr></thead>";
      var loadedBody = document.createElement("tbody");
      appendLoadedRows(loadedBody, risk.loaded, 0);
      loadedTable.appendChild(loadedBody);
      loadedWrap.appendChild(loadedTable);
      s.appendChild(loadedWrap);
    }

    if (risk.notes && risk.notes.length) {
      var ul = document.createElement("ul");
      ul.className = "note-list";
      risk.notes.forEach(function (note) {
        var li = document.createElement("li");
        li.textContent = note;
        ul.appendChild(li);
      });
      s.appendChild(ul);
    }
    return s;
  }

  function renderAnalysis(outcome) {
    if (!outcome || !outcome.ok || !outcome.report) {
      els.analysisEmpty.style.display = "flex";
      els.analysisBody.innerHTML = "";
      renderDiagnostics(outcome ? outcome.diagnostics : null);
      return;
    }
    state.analysis = outcome.report;
    var report = outcome.report;
    els.analysisEmpty.style.display = "none";
    els.analysisBody.innerHTML = "";

    var m = report.metrics;
    var metrics = document.createElement("div");
    metrics.className = "metrics";
    metrics.appendChild(metric("Functions", fmtNum(report.functions.length)));
    metrics.appendChild(metric("Statements", fmtNum(m.statements)));
    metrics.appendChild(metric("Expressions", fmtNum(m.expressions)));
    metrics.appendChild(metric("Branches", fmtNum(m.branches)));
    metrics.appendChild(metric("Loops", fmtNum(m.loops)));
    metrics.appendChild(metric("Cyclomatic", fmtNum(m.cyclomatic)));
    metrics.appendChild(metric("Strings", fmtNum(report.literals.distinct_strings)));
    metrics.appendChild(metric("Score", fmtNum(m.obfuscation_score) + "/100", true));
    els.analysisBody.appendChild(metrics);

    if (report.findings.length) {
      var f = section("Findings");
      report.findings.forEach(function (finding) {
        var item = document.createElement("div");
        item.className = "finding";
        var sev = document.createElement("span");
        sev.className = "sev " + (finding.severity === "high" ? "error" : (finding.severity === "medium" ? "warning" : "info"));
        sev.textContent = finding.severity;
        item.appendChild(sev);
        var body = document.createElement("div");
        var title = document.createElement("div");
        title.className = "finding-title";
        title.textContent = finding.title;
        body.appendChild(title);
        var detail = document.createElement("div");
        detail.className = "finding-detail";
        detail.textContent = finding.detail;
        body.appendChild(detail);
        item.appendChild(body);
        f.appendChild(item);
      });
      els.analysisBody.appendChild(f);
    }

    var behavior = riskSection(report.risk);
    if (behavior) els.analysisBody.appendChild(behavior);

    if (report.functions.length) {
      var s = section("Functions");
      var wrap = document.createElement("div");
      wrap.className = "table-wrap";
      var table = document.createElement("table");
      table.innerHTML = "<thead><tr><th>Name</th><th>Params</th><th>Stmts</th><th>Branches</th><th>Calls</th><th>Cyclomatic</th></tr></thead>";
      var tbody = document.createElement("tbody");
      report.functions.forEach(function (fn) {
        var tr = document.createElement("tr");
        var cells = [
          [fn.name, "name"],
          [String(fn.params) + (fn.vararg ? "+" : ""), "num"],
          [String(fn.statements), "num"],
          [String(fn.branches), "num"],
          [String(fn.calls), "num"],
          [String(fn.cyclomatic), "num"]
        ];
        cells.forEach(function (pair) {
          var td = document.createElement("td");
          td.className = pair[1];
          td.textContent = pair[0];
          tr.appendChild(td);
        });
        tbody.appendChild(tr);
      });
      table.appendChild(tbody);
      wrap.appendChild(table);
      s.appendChild(wrap);
      els.analysisBody.appendChild(s);
    }

    if (report.calls.length) {
      var c = section("Call edges");
      var wrapC = document.createElement("div");
      wrapC.className = "table-wrap";
      var tableC = document.createElement("table");
      tableC.innerHTML = "<thead><tr><th>From</th><th>To</th><th>Via</th><th>Line</th></tr></thead>";
      var bodyC = document.createElement("tbody");
      report.calls.slice(0, 250).forEach(function (edge) {
        var tr = document.createElement("tr");
        [[edge.from_name, "name"], [edge.to, "name"], [edge.via, ""], [String(edge.line), "num"]].forEach(function (pair) {
          var td = document.createElement("td");
          td.className = pair[1];
          td.textContent = pair[0];
          tr.appendChild(td);
        });
        bodyC.appendChild(tr);
      });
      tableC.appendChild(bodyC);
      wrapC.appendChild(tableC);
      c.appendChild(wrapC);
      els.analysisBody.appendChild(c);
    }

    if (report.literals.strings.length) {
      var st = section("String literals");
      var wrapS = document.createElement("div");
      wrapS.className = "table-wrap";
      var tableS = document.createElement("table");
      tableS.innerHTML = "<thead><tr><th>Text</th><th>Bytes</th><th>Uses</th><th>Entropy</th><th>Line</th></tr></thead>";
      var bodyS = document.createElement("tbody");
      report.literals.strings.slice(0, 200).forEach(function (lit) {
        var tr = document.createElement("tr");
        var text = lit.text.replace(/\n/g, "\\n");
        [[text, "name"], [String(lit.bytes), "num"], [String(lit.count), "num"], [lit.entropy.toFixed(2), "num"], [String(lit.line), "num"]].forEach(function (pair) {
          var td = document.createElement("td");
          td.className = pair[1];
          td.textContent = pair[0];
          tr.appendChild(td);
        });
        bodyS.appendChild(tr);
      });
      tableS.appendChild(bodyS);
      wrapS.appendChild(tableS);
      st.appendChild(wrapS);
      els.analysisBody.appendChild(st);
    }

    if (report.globals.length) {
      var g = section("Globals");
      var chips = document.createElement("div");
      chips.className = "chips";
      report.globals.forEach(function (name) {
        var chip = document.createElement("span");
        chip.className = "chip";
        chip.textContent = name;
        chips.appendChild(chip);
      });
      g.appendChild(chips);
      els.analysisBody.appendChild(g);
    }

    if (report.notes.length) {
      var n = section("Notes");
      var ul = document.createElement("ul");
      ul.className = "note-list";
      report.notes.forEach(function (note) {
        var li = document.createElement("li");
        li.textContent = note;
        ul.appendChild(li);
      });
      n.appendChild(ul);
      els.analysisBody.appendChild(n);
    }

    var status = document.createElement("div");
    status.className = "meta";
    status.textContent = report.language + " · " + report.lines + " lines · " + fmtMs(outcome.elapsed_ms);
    els.analysisBody.appendChild(status);
  }

  function renderVerification(v, report) {
    els.verifyBody.innerHTML = "";
    if (!v) {
      els.verifyEmpty.style.display = "flex";
      els.verifyEmpty.innerHTML = "";
      var p1 = document.createElement("p");
      p1.textContent = "No verification was produced.";
      var p2 = document.createElement("p");
      p2.className = "dim";
      p2.textContent = report && report.status === "unverified"
        ? "Verification was disabled or inconclusive for this run."
        : "Run Reconstruct with Verify enabled.";
      els.verifyEmpty.appendChild(p1);
      els.verifyEmpty.appendChild(p2);
      return;
    }
    els.verifyEmpty.style.display = "none";

    var head = document.createElement("div");
    head.style.display = "flex";
    head.style.gap = "10px";
    head.style.alignItems = "center";
    var pill = document.createElement("span");
    pill.className = "pill " + (v.status || "unverified");
    pill.textContent = v.status || "unknown";
    head.appendChild(pill);
    var m = document.createElement("span");
    m.className = "meta";
    m.textContent = fmtMs(v.elapsed_ms);
    head.appendChild(m);
    els.verifyBody.appendChild(head);

    var kv = document.createElement("dl");
    kv.className = "kv";
    kv.style.marginTop = "14px";
    addKv(kv, "Method", v.method || "—");
    addKv(kv, "Scope", v.scope || "—");
    addKv(kv, "Reparsed", v.reparsed ? "yes" : "no");
    addKv(kv, "Printer fixed point", v.printer_fixed_point ? "yes" : "no");
    addKv(kv, "Cases", v.matched_cases + " matched · " + v.mismatched_cases + " mismatched · " + v.inconclusive_cases + " inconclusive");
    if (v.reparse_error) addKv(kv, "Reparse error", v.reparse_error);
    if (v.roundtrip_note) addKv(kv, "Round trip", v.roundtrip_note);
    els.verifyBody.appendChild(kv);

    if (v.cases && v.cases.length) {
      var s = section("Executed profiles");
      var wrap = document.createElement("div");
      wrap.className = "table-wrap";
      var table = document.createElement("table");
      table.innerHTML = "<thead><tr><th>Profile</th><th>Verdict</th><th>Original</th><th>Output</th><th>Detail</th></tr></thead>";
      var body = document.createElement("tbody");
      v.cases.forEach(function (c) {
        var tr = document.createElement("tr");
        var verdict = document.createElement("td");
        verdict.textContent = c.verdict;
        verdict.className = "verdict " + c.verdict;
        var detail = c.detail || "";
        [
          [c.profile, "name"],
          [c.verdict, ""],
          [c.original.status, ""],
          [c.transformed.status, ""],
          [detail, ""]
        ].forEach(function (pair, index) {
          if (index === 1) { tr.appendChild(verdict); return; }
          var td = document.createElement("td");
          td.className = pair[1];
          td.textContent = pair[0];
          tr.appendChild(td);
        });
        body.appendChild(tr);
      });
      table.appendChild(body);
      wrap.appendChild(table);
      s.appendChild(wrap);
      els.verifyBody.appendChild(s);
    }

    if (v.findings && v.findings.length) {
      var f = section("Findings");
      v.findings.forEach(function (finding) {
        var item = document.createElement("div");
        item.className = "finding";
        var sev = document.createElement("span");
        sev.className = "sev " + (finding.severity === "error" ? "error" : "warning");
        sev.textContent = finding.severity;
        item.appendChild(sev);
        var body = document.createElement("div");
        var title = document.createElement("div");
        title.className = "finding-title";
        title.textContent = finding.kind;
        body.appendChild(title);
        var detail = document.createElement("div");
        detail.className = "finding-detail";
        detail.textContent = finding.message;
        body.appendChild(detail);
        item.appendChild(body);
        f.appendChild(item);
      });
      els.verifyBody.appendChild(f);
    }
  }

  /* ---------- runtime environment log ---------- */

  function adoptChunk(text, name) {
    if (!text) return;
    els.source.value = text;
    els.filename.value = name || "captured.lua";
    refreshSourceMeta();
    saveState();
    els.source.focus();
    toast("Captured chunk loaded into the input. Reconstruct it like any script.");
  }

  function chunkCard(text, index, meta) {
    var card = document.createElement("div");
    card.className = "chunk-card";
    var head = document.createElement("div");
    head.className = "chunk-head";
    var title = document.createElement("div");
    title.className = "chunk-title";
    title.textContent = "Chunk " + index;
    head.appendChild(title);
    var info = document.createElement("span");
    info.className = "chunk-meta";
    info.textContent = meta;
    head.appendChild(info);
    var use = document.createElement("button");
    use.className = "btn ghost";
    use.type = "button";
    use.textContent = "Use as input";
    use.addEventListener("click", function () {
      adoptChunk(text, "captured-" + index + ".lua");
    });
    head.appendChild(use);
    card.appendChild(head);
    var pre = document.createElement("pre");
    pre.className = "chunk-code";
    pre.textContent = text;
    card.appendChild(pre);
    return card;
  }

  function chunkMeta(chunk) {
    return fmtBytes(chunk.bytes || 0) + " · " + (chunk.lines || 0) + " lines · via "
      + (chunk.via_load ? "load" : "loadstring") + " · "
      + (chunk.compiled ? "compiled" : "refused")
      + (chunk.truncated ? " · prefix only" : "");
  }

  function renderRuntime(report, trace) {
    var chunks = [];
    if (report && report.dynamic) chunks = chunks.concat(report.dynamic);
    var traceChunks = trace && trace.trace && trace.trace.chunks ? trace.trace.chunks : [];
    var body = els.runtimeBody;
    body.innerHTML = "";
    var total = chunks.length + traceChunks.length;
    els.countRuntime.textContent = total ? String(total) : "";
    if (!total && !trace) {
      els.runtimeEmpty.style.display = "flex";
      body.hidden = true;
      return;
    }
    els.runtimeEmpty.style.display = "none";
    body.hidden = false;

    if (trace) {
      var head = section("Sandbox run");
      var kv = document.createElement("dl");
      kv.className = "kv";
      addKv(kv, "Status", trace.status || "-");
      addKv(kv, "Steps", fmtNum(trace.steps));
      addKv(kv, "Elapsed", fmtMs(trace.elapsed_ms));
      if (trace.returns && trace.returns.length) addKv(kv, "Returns", trace.returns.join(", "));
      var t = trace.trace;
      if (t) {
        addKv(kv, "Trace", t.level + " · " + t.events.length + " events"
          + (t.truncated ? " · capped" : ""));
        addKv(kv, "Calls", fmtNum(t.counters.calls) + " calls · " + fmtNum(t.counters.stdlib_calls) + " stdlib");
        addKv(kv, "Globals", fmtNum(t.counters.global_reads) + " reads · " + fmtNum(t.counters.global_writes) + " writes");
        addKv(kv, "Chunks", String(t.chunks.length) + (t.chunks_truncated ? " · capped" : ""));
      }
      head.appendChild(kv);
      body.appendChild(head);

      if (trace.output && trace.output.length) {
        var out = section("Output");
        var pre = document.createElement("pre");
        pre.className = "trace-output";
        pre.textContent = trace.output.join("\n");
        out.appendChild(pre);
        body.appendChild(out);
      }
      if (trace.error) {
        var err = section("Error");
        var p = document.createElement("p");
        p.className = "finding-detail";
        p.textContent = trace.error;
        err.appendChild(p);
        body.appendChild(err);
      }
      if (trace.simulated && trace.simulated.length) {
        var sim = section("Simulated");
        var ul = document.createElement("ul");
        ul.className = "note-list";
        trace.simulated.forEach(function (note) {
          var li = document.createElement("li");
          li.textContent = note;
          ul.appendChild(li);
        });
        sim.appendChild(ul);
        body.appendChild(sim);
      }
      if (t && t.events && t.events.length) {
        var evs = section("Environment events");
        var wrap = document.createElement("div");
        wrap.className = "table-wrap";
        var table = document.createElement("table");
        table.innerHTML = "<thead><tr><th>Kind</th><th>Line</th><th>Detail</th></tr></thead>";
        var tbody = document.createElement("tbody");
        t.events.slice(0, 200).forEach(function (ev) {
          var tr = document.createElement("tr");
          [ev.kind, ev.line ? String(ev.line) : "-", ev.detail].forEach(function (value, index) {
            var td = document.createElement("td");
            if (index === 1) td.className = "num";
            td.textContent = value;
            tr.appendChild(td);
          });
          tbody.appendChild(tr);
        });
        table.appendChild(tbody);
        wrap.appendChild(table);
        evs.appendChild(wrap);
        if (t.events.length > 200) {
          var more = document.createElement("p");
          more.className = "dim";
          more.textContent = (t.events.length - 200) + " more events not shown; use the JSON report for the whole log.";
          evs.appendChild(more);
        }
        body.appendChild(evs);
      }
    }

    if (chunks.length || traceChunks.length) {
      var cs = section("Chunks built at runtime");
      var p = document.createElement("p");
      p.className = "dim";
      p.textContent = "Text passed to load or loadstring while the original ran in the sandbox. This is evidence; it is not part of the verified output.";
      cs.appendChild(p);
      chunks.forEach(function (chunk, index) {
        cs.appendChild(chunkCard(chunk.code || "", index + 1, chunkMeta(chunk)));
      });
      traceChunks.forEach(function (chunk, index) {
        cs.appendChild(chunkCard(chunk.text || "", chunks.length + index + 1, chunkMeta(chunk)));
      });
      body.appendChild(cs);
    }
  }

  async function runTrace() {
    if (state.running) return;
    var source = els.source.value;
    if (!source.trim()) { toast("Paste a script first.", true); return; }
    state.input = source;
    setRunning(true, "tracing");
    try {
      var trace = await api("/run", {
        source: source,
        options: { trace: "full", trace_cap: 20000, analysis: false }
      });
      state.trace = trace;
      renderRuntime(state.report, trace);
      setRunning(false);
      var ok = trace.status === "completed";
      setVerdict(ok ? "verified" : "unverified", "Traced",
        ok ? "The sandbox ran the input and captured its environment log." : "The sandbox stopped before normal completion.");
      finishStatus("Trace complete · " + fmtNum(trace.steps) + " steps", ok ? "ok" : "warn");
      showTab("runtime");
    } catch (e) {
      fail(e.message);
    }
  }

  /* ---------- capabilities ---------- */

  async function openCapabilities() {
    var dialog = $("cap-dialog");
    var list = $("cap-list");
    if (!list.childElementCount) {
      list.textContent = "Loading…";
      try {
        var caps = await apiGet("/capabilities");
        list.innerHTML = "";
        caps.capabilities.forEach(function (cap) {
          var row = document.createElement("div");
          row.className = "cap";
          var support = document.createElement("span");
          support.className = "support " + cap.support;
          support.textContent = cap.support;
          row.appendChild(support);
          var body = document.createElement("div");
          var title = document.createElement("div");
          title.className = "cap-title";
          title.textContent = cap.title;
          body.appendChild(title);
          var detail = document.createElement("div");
          detail.className = "cap-detail";
          detail.textContent = cap.detail;
          body.appendChild(detail);
          if (cap.limit) {
            var limit = document.createElement("div");
            limit.className = "cap-limit";
            limit.textContent = "Limit: " + cap.limit;
            body.appendChild(limit);
          }
          row.appendChild(body);
          list.appendChild(row);
        });
      } catch (e) {
        list.textContent = "Could not load capabilities: " + e.message;
      }
    }
    dialog.showModal();
  }

  /* ---------- updates ---------- */

  var updateInfo = null;
  var updateSeq = 0;

  function setUpdateDot(available) {
    var dot = $("update-dot");
    if (dot) dot.hidden = !available;
  }

  function renderUpdate(status) {
    var line = $("about-update");
    var install = $("about-install");
    var release = $("about-release");
    updateInfo = status;
    line.classList.remove("warn");
    if (status.available) {
      line.textContent = "BAKA " + status.latest + " is available (you have " + status.current + ").";
      line.classList.add("available");
      release.hidden = false;
      release.textContent = status.release && status.release.name ? status.release.name : "";
      install.hidden = false;
      setUpdateDot(true);
    } else {
      line.textContent = "Up to date with release " + status.latest + ".";
      line.classList.remove("available");
      release.hidden = true;
      install.hidden = true;
      setUpdateDot(false);
    }
  }

  async function checkUpdate(force, announce) {
    var seq = ++updateSeq;
    var line = $("about-update");
    var install = $("about-install");
    line.textContent = "Checking for updates…";
    line.classList.remove("warn", "available");
    install.hidden = true;
    try {
      var status = await apiGet("/update" + (force ? "?force=true" : ""));
      if (seq !== updateSeq) return;
      renderUpdate(status);
      if (status.available && (force || announce)) {
        toast("BAKA " + status.latest + " is available — open About to update.");
      } else if (force && !status.available) {
        toast("BAKA " + status.current + " is up to date.");
      }
    } catch (e) {
      if (seq !== updateSeq) return;
      updateInfo = null;
      line.textContent = "Could not check for updates: " + e.message;
      line.classList.add("warn");
      install.hidden = true;
      $("about-release").hidden = true;
      setUpdateDot(false);
      if (force) toast(e.message, true);
    }
  }

  async function installUpdate() {
    updateSeq += 1;
    var button = $("about-install");
    var checkButton = $("about-check");
    var line = $("about-update");
    button.disabled = true;
    checkButton.disabled = true;
    line.classList.remove("warn", "available");
    line.textContent = "Downloading BAKA " + (updateInfo ? updateInfo.latest : "") + " and verifying its checksum…";
    try {
      var result = await api("/update/apply", {});
      line.textContent = "Installed " + result.installed + ". Reopening BAKA…";
      line.classList.add("available");
      setUpdateDot(false);
    } catch (e) {
      // The request can end while the old process restarts after a successful
      // install, so the message stays actionable instead of claiming failure.
      line.textContent = "Update request ended: " + e.message + " If no new window appears, start BAKA again.";
      line.classList.add("warn");
      button.disabled = false;
      checkButton.disabled = false;
    }
  }

  /* ---------- persistence ---------- */

  var STORAGE_KEY = "baka.workspace.v1";
  var AI_KEY = "baka.ai.v1";

  function saveState() {
    try {
      var payload = {
        source: els.source.value.slice(0, 4 * 1024 * 1024),
        filename: els.filename.value,
        options: collectOptions()
      };
      localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
    } catch (e) { /* storage may be unavailable; ignore */ }
  }

  function restoreState() {
    try {
      var raw = localStorage.getItem(STORAGE_KEY);
      if (!raw) return false;
      var payload = JSON.parse(raw);
      if (typeof payload.source === "string") els.source.value = payload.source;
      if (payload.filename) els.filename.value = payload.filename;
      var o = payload.options || {};
      if (o.mode) $("opt-mode").value = o.mode;
      if (o.dialect) $("opt-dialect").value = o.dialect;
      if (typeof o.verify === "boolean") $("opt-verify").checked = o.verify;
      if (typeof o.differential === "boolean") $("opt-differential").checked = o.differential;
      if (typeof o.analysis === "boolean") $("opt-analysis").checked = o.analysis;
      if (typeof o.evaluate_calls === "boolean") $("opt-evaluate").checked = o.evaluate_calls;
      if (typeof o.closed_prefix === "boolean") $("opt-prefix").checked = o.closed_prefix;
      if (typeof o.inline === "boolean") $("opt-inline").checked = o.inline;
      if (typeof o.unroll === "boolean") $("opt-unroll").checked = o.unroll;
      if (typeof o.whole_program === "boolean") $("opt-whole").checked = o.whole_program;
      if (typeof o.indent === "number") $("opt-indent").value = String(o.indent);
      if (typeof o.max_rounds === "number") $("opt-rounds").value = String(o.max_rounds);
      return true;
    } catch (e) { return false; }
  }

  /* ---------- AI settings ---------- */

  var AI_DEFAULTS = {
    provider: "local",
    device: "auto",
    threads: "",
    modelPath: "",
    groqKey: "",
    openrouterKey: "",
    endpoint: "",
    model: "",
    customKey: "",
    headers: ""
  };

  var ai = readAiConfig();

  function readAiConfig() {
    var config = {};
    for (var key in AI_DEFAULTS) config[key] = AI_DEFAULTS[key];
    try {
      var raw = localStorage.getItem(AI_KEY);
      if (raw) {
        var saved = JSON.parse(raw);
        for (var name in config) {
          if (saved[name] !== undefined && saved[name] !== null) config[name] = saved[name];
        }
      }
    } catch (e) { /* start from the defaults */ }
    return config;
  }

  function aiProviderKey(provider) {
    if (provider === "groq") return ai.groqKey || "";
    if (provider === "openrouter") return ai.openrouterKey || "";
    return "";
  }

  function storeAiProviderKey(provider, value) {
    if (provider === "groq") ai.groqKey = value;
    else if (provider === "openrouter") ai.openrouterKey = value;
  }

  function persistAi() {
    try { localStorage.setItem(AI_KEY, JSON.stringify(ai)); } catch (e) { /* ignore */ }
  }

  function saveAiSettings() {
    ai.provider = $("ai-provider").value;
    ai.device = $("ai-device").value;
    ai.threads = $("ai-threads").value;
    ai.modelPath = $("ai-model-path").value;
    ai.endpoint = $("ai-endpoint").value;
    ai.model = $("ai-custom-model").value;
    ai.customKey = $("ai-custom-key").value;
    ai.headers = $("ai-headers").value;
    persistAi();
  }

  function applyAiSettings() {
    $("ai-provider").value = ai.provider;
    $("ai-device").value = ai.device || "auto";
    $("ai-threads").value = ai.threads || "";
    $("ai-model-path").value = ai.modelPath || "";
    $("ai-endpoint").value = ai.endpoint || "";
    $("ai-custom-model").value = ai.model || "";
    $("ai-custom-key").value = ai.customKey || "";
    $("ai-headers").value = ai.headers || "";
    syncProviderFields();
  }

  function providerNote(provider) {
    if (provider === "local") {
      return "The embedded model runs on this machine. Source text never leaves it.";
    }
    if (provider === "local-gguf") {
      return "Your .gguf file runs on this machine. Source text never leaves it.";
    }
    if (provider === "groq") {
      return "Only the short evidence clause for one local is sent, never the whole script.";
    }
    if (provider === "openrouter") {
      return "Only the short evidence clause for one local is sent, never the whole script.";
    }
    return "Sends one short evidence clause per local to your own endpoint.";
  }

  function syncProviderFields() {
    var provider = $("ai-provider").value;
    $("ai-local").hidden = provider !== "local";
    $("ai-gguf").hidden = provider !== "local-gguf";
    $("ai-key").hidden = provider !== "groq" && provider !== "openrouter";
    $("ai-custom").hidden = provider !== "custom";
    $("ai-key-title").textContent = provider === "groq" ? "GROQ API key" : "OpenRouter API key";
    $("ai-note").textContent = providerNote(provider);
    $("ai-api-key").value = aiProviderKey(provider);
    var c = $("ai-model-path").value.trim();
    if (provider === "local-gguf") {
      $("ai-model-line").textContent = c ? "Model: " + c : "Model: choose a .gguf file";
    } else if (provider === "custom") {
      var custom = $("ai-custom-model").value.trim();
      $("ai-model-line").textContent = custom ? "Model: " + custom : "Model: set a model ID";
    } else if (provider === "local") {
      $("ai-model-line").textContent = "Model: embedded in this build";
    } else {
      $("ai-model-line").textContent = "Model: automatic — the fastest free chat model is chosen when you rename";
    }
  }

  function currentProvider() {
    var provider = $("ai-provider").value;
    var payload = { kind: provider };
    var threads = parseInt($("ai-threads").value, 10);
    if (provider === "local" || provider === "local-gguf") {
      payload.device = $("ai-device").value;
      if (threads > 0) payload.threads = threads;
    }
    if (provider === "local-gguf") {
      payload.model = $("ai-model-path").value.trim();
    } else if (provider === "groq" || provider === "openrouter") {
      payload.key = $("ai-api-key").value.trim();
    } else if (provider === "custom") {
      payload.model = $("ai-custom-model").value.trim();
      payload.endpoint = $("ai-endpoint").value.trim();
      var key = $("ai-custom-key").value.trim();
      if (key) payload.key = key;
      var headers = $("ai-headers").value.trim();
      if (headers) payload.headers = headers;
    }
    return payload;
  }

  function providerLabel() {
    var provider = $("ai-provider").value;
    if (provider === "local") return "the embedded model";
    if (provider === "local-gguf") return "the local GGUF model";
    if (provider === "groq") return "GROQ";
    if (provider === "openrouter") return "OpenRouter";
    return "the custom endpoint";
  }

  function updateModeHint() {
    var hints = {
      clean: "Readable reconstruction with proven rewrites only.",
      faithful: "Keep the original shapes; rewrite only what is proven.",
      aggressive: "Apply every proven rewrite, including loop unrolling.",
      analysis: "Annotate the structure without claiming a clean output."
    };
    var hint = $("mode-hint");
    if (hint) hint.textContent = hints[$("opt-mode").value] || "";
  }

  /* ---------- settings dialog ---------- */

  function showSettingsTab(name) {
    state.settingsTab = name;
    var tabs = document.querySelectorAll(".settings-tab");
    for (var i = 0; i < tabs.length; i += 1) {
      var on = tabs[i].getAttribute("data-settings") === name;
      tabs[i].classList.toggle("active", on);
      tabs[i].setAttribute("aria-selected", on ? "true" : "false");
    }
    var panes = document.querySelectorAll(".settings-pane");
    for (var j = 0; j < panes.length; j += 1) {
      panes[j].hidden = false;
      panes[j].classList.toggle("active", panes[j].id === "settings-" + name);
    }
    if (name === "ai") syncProviderFields();
    if (name === "about") checkUpdate(false, false);
  }

  function openSettings(tab) {
    showSettingsTab(tab || "general");
    $("settings-dialog").showModal();
  }

  function closeSettings() {
    $("settings-dialog").close();
  }

  async function checkAiKey() {
    var button = $("ai-check");
    var line = $("ai-model-line");
    button.disabled = true;
    line.textContent = "Contacting " + providerLabel() + "…";
    try {
      var selection = await api("/rename/models", currentProvider());
      state.aiModels[$("ai-provider").value] = selection;
      line.textContent = "Model: " + (selection.selected || "automatic") +
        (selection.note ? " · " + selection.note : "");
      toast("The provider accepted the settings.");
    } catch (e) {
      line.textContent = "Could not select a model: " + e.message;
      toast(e.message, true);
    } finally {
      button.disabled = false;
    }
  }

  async function browseGguf() {
    if (!state.desktop) {
      $("ai-model-path").focus();
      toast("Browse uses the system dialog in the desktop window. Type the path here in a browser.", true);
      return;
    }
    try {
      var picked = await api("/window/pick-model", {});
      if (picked && picked.path) {
        $("ai-model-path").value = picked.path;
        saveAiSettings();
        syncProviderFields();
      }
    } catch (e) {
      toast(e.message, true);
    }
  }

  /* ---------- explicit renamer ---------- */

  function canRename() {
    return !!(state.health && state.health.features && state.health.features.renamer);
  }

  function maybeStartRename() {
    if (!canRename()) return;
    if (state.renaming) return;
    if (!state.report || !state.report.code) {
      toast("Reconstruct a script first.", true);
      return;
    }
    if (state.rename && state.renameBase === state.report.code) return;
    if (state.renameError && state.renameBase === state.report.code) return;
    runRename();
  }

  async function runRename() {
    if (state.renaming) return;
    if (!state.report || !state.report.code) {
      toast("Reconstruct a script first.", true);
      return;
    }
    var base = state.report.code;
    state.renaming = true;
    state.renameBase = base;
    state.renameError = null;
    $("btn-rename").disabled = true;
    $("btn-rename").classList.add("busy");
    $("rename-sub").textContent = "Naming locals with " + providerLabel() +
      ". Local models and hosted providers can take a while.";
    els.renameEmpty.hidden = true;
    els.renameBody.hidden = false;
    els.renameMeta.textContent = "Working…";
    els.renameChanges.innerHTML = "";
    els.renameDiff.innerHTML = "";
    setRenameCode("");
    try {
      var outcome = await api("/rename", { source: base, provider: currentProvider() });
      state.rename = outcome;
      renderRename(outcome, base);
    } catch (e) {
      state.rename = null;
      state.renameError = e.message;
      els.renameBody.hidden = true;
      els.renameEmpty.hidden = false;
      $("rename-empty-title").textContent = "Renaming failed";
      $("rename-empty-hint").textContent = e.message;
      $("rename-sub").textContent = "Reconstruction never depends on this step.";
      toast(e.message, true);
    } finally {
      state.renaming = false;
      $("btn-rename").disabled = false;
      $("btn-rename").classList.remove("busy");
    }
  }

  function renamePill(label, value, warn) {
    var pill = document.createElement("span");
    pill.className = "rename-pill" + (warn ? " warn" : "");
    var strong = document.createElement("b");
    strong.textContent = label;
    pill.appendChild(strong);
    pill.appendChild(document.createTextNode(" " + value));
    return pill;
  }

  function renderRename(outcome, base) {
    els.renameEmpty.hidden = true;
    els.renameBody.hidden = false;
    setRenameCode(outcome.code || "");

    els.renameMeta.innerHTML = "";
    els.renameMeta.appendChild(renamePill("Namer", outcome.namer || "unknown"));
    if (outcome.model) els.renameMeta.appendChild(renamePill("Model", outcome.model));
    if (outcome.device) els.renameMeta.appendChild(renamePill("Device", outcome.device));
    els.renameMeta.appendChild(renamePill("Renamed", String(outcome.renamed.length)));
    els.renameMeta.appendChild(renamePill("Kept", String(outcome.skipped)));
    els.renameMeta.appendChild(renamePill("Time", fmtMs(outcome.elapsed_ms)));
    if (outcome.unavailable) {
      els.renameMeta.appendChild(renamePill("Unavailable", outcome.unavailable, true));
    }

    els.renameChanges.innerHTML = "";
    outcome.renamed.forEach(function (hint) {
      var chip = document.createElement("span");
      chip.className = "rename-chip";
      var from = document.createElement("b");
      from.textContent = hint.from;
      chip.appendChild(from);
      chip.appendChild(document.createTextNode(" → " + hint.to));
      els.renameChanges.appendChild(chip);
    });
    if (!outcome.renamed.length) {
      var none = document.createElement("span");
      none.className = "rename-pill";
      none.textContent = outcome.unavailable
        ? "The namer did not run; every spelling was kept."
        : "The namer kept every spelling.";
      els.renameChanges.appendChild(none);
    }

    renderDiff(base, outcome.code || "", els.renameDiff, els.renameDiffEmpty);
    $("rename-sub").textContent = "Explicit naming pass over the reconstruction. The reconstructed result itself is unchanged.";
    if (outcome.unavailable) {
      toast("Renaming was unavailable: " + outcome.unavailable, true);
    }
  }

  /* ---------- window chrome ---------- */

  function windowAction(path) {
    return fetch("/api/v1" + path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{}"
    }).catch(function () {});
  }

  function setMaxIcon() {
    var icon = $("win-max-icon");
    if (!icon) return;
    icon.setAttribute("href", state.maximized ? "#i-restore" : "#i-max");
    $("win-max").title = state.maximized ? "Restore" : "Maximize";
    $("win-max").setAttribute("aria-label", $("win-max").title);
  }

  async function refreshWindowState() {
    if (!state.desktop) return;
    try {
      var win = await apiGet("/window");
      state.maximized = !!win.maximized;
      setMaxIcon();
    } catch (e) { /* the server may be restarting; the next resize retries */ }
  }

  async function initWindowChrome(health) {
    if (!health || !health.features || !health.features.desktop) return;
    state.desktop = true;
    document.body.classList.add("desktop");
    $("window-controls").hidden = false;
    await refreshWindowState();
  }

  async function toggleMaximize() {
    if (!state.desktop) return;
    try {
      var result = await api("/window/maximize", {});
      state.maximized = !!result.maximized;
      setMaxIcon();
    } catch (e) { /* the window is already closing */ }
  }

  /* ---------- wiring ---------- */

  els.source.addEventListener("input", function () {
    refreshSourceMeta();
    clearTimeout(saveState._timer);
    saveState._timer = setTimeout(saveState, 500);
  });

  els.source.addEventListener("scroll", function () {
    els.gutter.scrollTop = els.source.scrollTop;
  });

  els.source.addEventListener("keydown", function (ev) {
    if (ev.key === "Tab") {
      ev.preventDefault();
      var start = els.source.selectionStart;
      var end = els.source.selectionEnd;
      els.source.setRangeText("  ", start, end, "end");
      refreshSourceMeta();
    }
    if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter") {
      ev.preventDefault();
      if (ev.shiftKey) startJob("analyze");
      else startJob("deobfuscate");
    }
  });

  window.addEventListener("dragover", function (ev) {
    if (ev.dataTransfer && Array.prototype.indexOf.call(ev.dataTransfer.types || [], "Files") !== -1) {
      ev.preventDefault();
      document.body.classList.add("dropping");
    }
  });
  window.addEventListener("dragleave", function (ev) {
    if (!ev.relatedTarget) document.body.classList.remove("dropping");
  });
  window.addEventListener("drop", function (ev) {
    if (!ev.dataTransfer) return;
    ev.preventDefault();
    document.body.classList.remove("dropping");
    var files = ev.dataTransfer.files;
    if (files && files.length) loadDroppedFile(files[0]);
  });

  $("btn-run").addEventListener("click", function () { startJob("deobfuscate"); });
  $("btn-analyze").addEventListener("click", function () { startJob("analyze"); });
  $("btn-trace").addEventListener("click", function () { runTrace(); });

  var tabs = document.querySelectorAll(".tab");
  for (var t = 0; t < tabs.length; t += 1) {
    tabs[t].addEventListener("click", function (ev) {
      showTab(ev.currentTarget.getAttribute("data-tab"));
    });
  }

  $("btn-copy").addEventListener("click", async function () {
    var code = state.report ? state.report.code : "";
    if (!code) { toast("Nothing to copy yet.", true); return; }
    try {
      await navigator.clipboard.writeText(code);
      toast("Output copied.");
      $("btn-copy").classList.add("flash");
      setTimeout(function () { $("btn-copy").classList.remove("flash"); }, 900);
    } catch (e) {
      toast("Clipboard is unavailable in this context.", true);
    }
  });

  $("btn-download").addEventListener("click", function () {
    var code = state.report ? state.report.code : "";
    if (!code) { toast("Nothing to save yet.", true); return; }
    var name = els.filename.value || "recovered.lua";
    if (!/\.[a-z0-9]+$/i.test(name)) name += ".lua";
    var blob = new Blob([code], { type: "text/plain;charset=utf-8" });
    var url = URL.createObjectURL(blob);
    var a = document.createElement("a");
    a.href = url;
    a.download = name.replace(/\.[a-z0-9]+$/i, "") + ".recovered.lua";
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    setTimeout(function () { URL.revokeObjectURL(url); }, 2000);
  });

  $("btn-fetch").addEventListener("click", function () {
    var dialog = $("url-dialog");
    dialog.showModal();
    setTimeout(function () { $("url-input").focus(); }, 30);
  });

  /* Accept a pasted sentence, not just a perfectly typed URL: pull the first
     URL out of the text, and add https:// to a bare domain. */
  function extractUrl(raw) {
    var text = String(raw || "").trim();
    if (!text) return "";
    var match = text.match(/https?:\/\/[^\s<>"'`]+/i);
    var candidate;
    if (match) {
      candidate = match[0];
    } else {
      match = text.match(/(?:^|[\s(<"'`])((?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}(?::\d{1,5})?(?:\/[^\s<>"'`]*)?)/i);
      candidate = match ? match[1] : text;
    }
    candidate = candidate.replace(/^[<("'`]+/, "").replace(/[.,;:!?>)"'`]+$/, "");
    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(candidate)) return candidate;
    if (/^(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}(?::\d{1,5})?(?:\/.*)?$/i.test(candidate)) {
      return "https://" + candidate;
    }
    return text;
  }

  $("url-confirm").addEventListener("click", async function (ev) {
    ev.preventDefault();
    var raw = $("url-input").value.trim();
    if (!raw) { $("url-input").focus(); return; }
    var url = extractUrl(raw);
    $("url-input").value = url;
    var dialog = $("url-dialog");
    try {
      var doc = await api("/fetch", { url: url });
      els.source.value = doc.source;
      try {
        var path = new URL(doc.final_url).pathname.split("/").filter(Boolean).pop();
        if (path) els.filename.value = path;
      } catch (e) { /* keep the current name */ }
      refreshSourceMeta();
      saveState();
      dialog.close();
      toast("Fetched " + fmtBytes(doc.bytes) + " (" + doc.encoding + ").");
    } catch (e) {
      toast(e.message, true);
    }
  });

  $("url-cancel").addEventListener("click", function () { $("url-dialog").close(); });
  $("url-dialog").addEventListener("close", function () {
    $("url-input").value = "";
  });

  $("url-input").addEventListener("keydown", function (ev) {
    if (ev.key === "Enter") { ev.preventDefault(); $("url-confirm").click(); }
  });

  $("cap-close").addEventListener("click", function () { $("cap-dialog").close(); });

  $("btn-settings").addEventListener("click", function () { openSettings("general"); });
  $("settings-x").addEventListener("click", closeSettings);
  $("settings-close").addEventListener("click", closeSettings);
  $("settings-dialog").addEventListener("click", function (ev) {
    if (ev.target === $("settings-dialog")) closeSettings();
  });

  var settingsTabs = document.querySelectorAll(".settings-tab");
  for (var st = 0; st < settingsTabs.length; st += 1) {
    settingsTabs[st].addEventListener("click", function (ev) {
      showSettingsTab(ev.currentTarget.getAttribute("data-settings"));
    });
  }

  $("about-capabilities").addEventListener("click", function () {
    closeSettings();
    openCapabilities();
  });
  $("about-check").addEventListener("click", function () { checkUpdate(true, false); });
  $("about-install").addEventListener("click", installUpdate);

  ["opt-mode", "opt-dialect", "opt-verify", "opt-differential", "opt-analysis", "opt-evaluate", "opt-inline", "opt-unroll", "opt-whole", "opt-indent", "opt-rounds"].forEach(function (id) {
    $(id).addEventListener("change", function () {
      updateModeHint();
      saveState();
    });
  });
  els.filename.addEventListener("input", function () {
    clearTimeout(saveState._timer);
    saveState._timer = setTimeout(saveState, 500);
  });

  $("ai-provider").addEventListener("change", function () {
    storeAiProviderKey(ai.provider, $("ai-api-key").value);
    ai.provider = this.value;
    saveAiSettings();
    syncProviderFields();
  });
  $("ai-api-key").addEventListener("input", function () {
    storeAiProviderKey($("ai-provider").value, this.value);
    persistAi();
  });
  ["ai-device", "ai-threads", "ai-model-path", "ai-endpoint", "ai-custom-model", "ai-custom-key", "ai-headers"].forEach(function (id) {
    $(id).addEventListener("input", function () {
      saveAiSettings();
      if (id === "ai-model-path" || id === "ai-custom-model") syncProviderFields();
    });
    $(id).addEventListener("change", saveAiSettings);
  });
  $("ai-reveal").addEventListener("click", function () {
    var field = $("ai-api-key");
    field.type = field.type === "password" ? "text" : "password";
    this.title = field.type === "password" ? "Show the key" : "Hide the key";
  });
  $("ai-check").addEventListener("click", checkAiKey);
  $("ai-browse").addEventListener("click", browseGguf);

  $("btn-rename").addEventListener("click", runRename);

  $("win-min").addEventListener("click", function () { windowAction("/window/minimize"); });
  $("win-max").addEventListener("click", toggleMaximize);
  $("win-close").addEventListener("click", function () { windowAction("/window/close"); });
  $("titlebar-drag").addEventListener("mousedown", function (ev) {
    if (!state.desktop || ev.button !== 0 || ev.target.closest("button")) return;
    windowAction("/window/drag");
  });
  $("titlebar-drag").addEventListener("dblclick", function (ev) {
    if (!state.desktop || ev.target.closest("button")) return;
    toggleMaximize();
  });

  /* ---------- boot ---------- */

  restoreState();
  applyAiSettings();
  updateModeHint();
  refreshSourceMeta();
  setCode("");

  var SAMPLE = 'local payload = "\\107\\104\\111\\111\\114"\nlocal function decode(s)\n  local out = {}\n  for i = 1, #s do\n    out[i] = string.char(s:byte(i) - 3)\n  end\n  return table.concat(out)\nend\nprint(decode(payload))\n';

  (function () {
    placeInk();
    requestAnimationFrame(function () {
      requestAnimationFrame(function () { $("tab-ink").classList.add("ready"); });
    });
    var resizeTimer = null;
    window.addEventListener("resize", function () {
      placeInk();
      clearTimeout(resizeTimer);
      resizeTimer = setTimeout(refreshWindowState, 180);
    });
    if (document.fonts && document.fonts.ready) document.fonts.ready.then(placeInk);
    $("btn-sample").addEventListener("click", function () {
      els.filename.value = "sample.lua";
      els.source.value = SAMPLE;
      els.source.focus();
      refreshSourceMeta();
      saveState();
    });
    $("btn-hint-url").addEventListener("click", function () { $("btn-fetch").click(); });
    window.addEventListener("keydown", function (ev) {
      if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter" && ev.target !== els.source) {
        ev.preventDefault();
        startJob(ev.shiftKey ? "analyze" : "deobfuscate");
      }
    });
  })();

  apiGet("/health").then(function (health) {
    state.health = health;
    $("engine-version").textContent = "v" + health.version;
    $("about-version").textContent = "v" + health.version;
    $("about-engine").textContent = health.version;
    $("about-channel").textContent = /-ai$/.test(health.version)
      ? "AI build"
      : (/-dev$/.test(health.version) ? "Developer build" : "Standard build");
    var aiBuild = !!(health.features && health.features.renamer);
    $("tab-rename").hidden = !aiBuild;
    $("settings-ai-tab").hidden = !aiBuild;
    if (!aiBuild && state.settingsTab === "ai") showSettingsTab("general");
    if (aiBuild) {
      $("rename-sub").textContent = "This step runs only when you open this tab. Reconstruction never waits for it.";
    }
    initWindowChrome(health);
    // Check in the background at startup; About shows the result and a dot
    // appears on the settings button when an update exists.
    checkUpdate(false, true);
  }).catch(function () {
    $("engine-version").textContent = "offline";
    finishStatus("Engine unreachable", "warn");
  });
})();
