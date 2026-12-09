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
    pollBusy: false,
    report: null,
    reportInput: "",
    analysis: null,
    analysisOutcome: null,
    verification: null,
    lastKind: null,
    sourceLines: 0,
    input: "",
    health: null,
    rename: null,
    renameBase: "",
    renaming: false,
    desktop: false,
    mobile: false,
    maximized: false,
    aiModels: {},
    progressStart: 0,
    progressEta: null,
    runSeq: 0,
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
    fileInput: $("file-input"),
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

  /* ---------- custom selects ---------- */

  var selectOpen = null;
  var selectSeq = 0;

  function initSelects() {
    var selects = document.querySelectorAll("select");
    for (var i = 0; i < selects.length; i += 1) enhanceSelect(selects[i]);
  }

  function enhanceSelect(select) {
    if (select.getAttribute("data-enhanced") === "custom") return;
    select.setAttribute("data-enhanced", "custom");
    select.classList.add("native-select");
    // The trigger is the combobox the user sees and drives. The native select
    // only carries the value, so it must leave the tab order and the
    // accessibility tree instead of appearing as a second, invisible control.
    select.tabIndex = -1;
    select.setAttribute("aria-hidden", "true");

    var fieldLabel = "";
    var labelEl = select.closest("label.field");
    if (labelEl) {
      var nameEl = labelEl.querySelector("span");
      fieldLabel = nameEl ? nameEl.textContent.trim() : "";
      var field = document.createElement("div");
      field.className = labelEl.className;
      while (labelEl.firstChild) field.appendChild(labelEl.firstChild);
      labelEl.parentNode.replaceChild(field, labelEl);
    }

    var wrap = document.createElement("span");
    wrap.className = "select";
    select.parentNode.insertBefore(wrap, select);
    wrap.appendChild(select);

    var trigger = document.createElement("button");
    trigger.type = "button";
    trigger.className = "select-trigger";
    trigger.setAttribute("role", "combobox");
    trigger.setAttribute("aria-haspopup", "listbox");
    trigger.setAttribute("aria-expanded", "false");
    if (fieldLabel) trigger.setAttribute("aria-label", fieldLabel);

    var label = document.createElement("span");
    label.className = "select-label";
    trigger.appendChild(label);

    var chevron = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    chevron.setAttribute("class", "ico select-chevron");
    chevron.setAttribute("aria-hidden", "true");
    var chevronUse = document.createElementNS("http://www.w3.org/2000/svg", "use");
    chevronUse.setAttribute("href", "#i-chevron");
    chevron.appendChild(chevronUse);
    trigger.appendChild(chevron);

    var menu = document.createElement("div");
    menu.className = "select-menu";
    menu.id = "baka-select-" + (++selectSeq);
    menu.setAttribute("role", "listbox");
    if (fieldLabel) menu.setAttribute("aria-label", fieldLabel);
    trigger.setAttribute("aria-controls", menu.id);

    var optionEls = [];
    for (var oi = 0; oi < select.options.length; oi += 1) {
      var option = select.options[oi];
      var item = document.createElement("div");
      item.className = "select-option";
      item.id = menu.id + "-" + oi;
      item.setAttribute("role", "option");
      item.dataset.value = option.value;
      if (option.disabled) {
        item.classList.add("is-disabled");
        item.setAttribute("aria-disabled", "true");
      }

      var text = document.createElement("span");
      text.className = "so-text";
      var parts = option.textContent.split(" — ");
      var title = document.createElement("span");
      title.className = "so-label";
      title.textContent = parts[0];
      text.appendChild(title);
      if (parts.length > 1) {
        var hint = document.createElement("span");
        hint.className = "so-hint";
        hint.textContent = parts.slice(1).join(" — ");
        text.appendChild(hint);
      }

      var check = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      check.setAttribute("class", "ico select-check");
      check.setAttribute("aria-hidden", "true");
      var checkUse = document.createElementNS("http://www.w3.org/2000/svg", "use");
      checkUse.setAttribute("href", "#i-check");
      check.appendChild(checkUse);

      item.appendChild(text);
      item.appendChild(check);
      menu.appendChild(item);
      optionEls.push(item);
    }

    wrap.appendChild(trigger);
    (select.closest("dialog") || document.body).appendChild(menu);

    function sync() {
      var current = select.options[select.selectedIndex];
      label.textContent = current ? current.textContent.replace(/\s+/g, " ").trim() : "";
      for (var i = 0; i < optionEls.length; i += 1) {
        var on = !!select.options[i] && select.options[i].selected;
        optionEls[i].classList.toggle("selected", on);
        optionEls[i].setAttribute("aria-selected", on ? "true" : "false");
      }
    }

    function syncDisabled() {
      var off = !!select.disabled;
      wrap.classList.toggle("is-disabled", off);
      trigger.disabled = off;
      trigger.setAttribute("aria-disabled", off ? "true" : "false");
      if (off && selectOpen && selectOpen.menu === menu) close();
    }

    var active = -1;

    function setActive(index) {
      if (index < 0 || index >= optionEls.length) return;
      if (optionEls[index].classList.contains("is-disabled")) return;
      active = index;
      for (var i = 0; i < optionEls.length; i += 1) optionEls[i].classList.toggle("active", i === index);
      trigger.setAttribute("aria-activedescendant", optionEls[index].id);
      var item = optionEls[index];
      var top = item.offsetTop;
      var bottom = top + item.offsetHeight;
      if (top < menu.scrollTop) menu.scrollTop = top;
      else if (bottom > menu.scrollTop + menu.clientHeight) menu.scrollTop = bottom - menu.clientHeight;
    }

    function move(delta) {
      if (!optionEls.length) return;
      var index = active;
      for (var step = 0; step < optionEls.length; step += 1) {
        index = ((index + delta) % optionEls.length + optionEls.length) % optionEls.length;
        if (!optionEls[index].classList.contains("is-disabled")) { setActive(index); return; }
      }
    }

    function edge(last) {
      if (!optionEls.length) return;
      var index = last ? optionEls.length - 1 : 0;
      var step = last ? -1 : 1;
      for (var i = 0; i < optionEls.length; i += 1) {
        if (!optionEls[index].classList.contains("is-disabled")) { setActive(index); return; }
        index += step;
      }
    }

    function commit(value) {
      var changed = select.value !== value;
      if (changed) {
        select.value = value;
        select.dispatchEvent(new Event("change", { bubbles: true }));
      }
      close();
      trigger.focus();
    }

    function commitActive() {
      if (active < 0) return;
      commit(optionEls[active].dataset.value);
    }

    var typeBuffer = "";
    var typeTimer = null;
    function typeahead(ch) {
      typeBuffer += ch.toLowerCase();
      clearTimeout(typeTimer);
      typeTimer = setTimeout(function () { typeBuffer = ""; }, 600);
      for (var step = 1; step <= optionEls.length; step += 1) {
        var index = (Math.max(active, -1) + step) % optionEls.length;
        var item = optionEls[index];
        if (item.classList.contains("is-disabled")) continue;
        if (item.textContent.toLowerCase().indexOf(typeBuffer) === 0) { setActive(index); return; }
      }
    }

    function open() {
      if (select.disabled) return;
      if (selectOpen && selectOpen.menu !== menu) selectOpen.close();
      var host = select.closest("dialog") || document.body;
      if (menu.parentNode !== host) host.appendChild(menu);

      var rect = trigger.getBoundingClientRect();
      var vw = document.documentElement.clientWidth;
      var vh = document.documentElement.clientHeight;
      menu.style.minWidth = Math.round(rect.width) + "px";
      menu.style.maxWidth = Math.min(440, vw - 16) + "px";
      menu.style.maxHeight = Math.min(320, vh - 20) + "px";
      menu.style.left = "0px";
      menu.style.top = "0px";
      menu.classList.add("open");
      wrap.classList.add("open");
      trigger.setAttribute("aria-expanded", "true");

      var box = menu.getBoundingClientRect();
      var left = Math.max(8, Math.min(rect.left, vw - box.width - 8));
      var below = vh - rect.bottom - 10;
      var above = rect.top - 10;
      var flip = box.height > below && above > below;
      menu.classList.toggle("above", flip);
      var top = flip ? rect.top - box.height - 6 : rect.bottom + 6;
      top = Math.max(8, Math.min(top, vh - box.height - 8));
      menu.style.left = Math.round(left) + "px";
      menu.style.top = Math.round(top) + "px";

      selectOpen = { menu: menu, wrap: wrap, trigger: trigger, close: close, move: move, edge: edge, commitActive: commitActive, typeahead: typeahead };
      setActive(select.selectedIndex);
    }

    function close() {
      menu.classList.remove("open", "above");
      wrap.classList.remove("open");
      trigger.setAttribute("aria-expanded", "false");
      trigger.removeAttribute("aria-activedescendant");
      active = -1;
      for (var i = 0; i < optionEls.length; i += 1) optionEls[i].classList.remove("active");
      if (selectOpen && selectOpen.menu === menu) selectOpen = null;
    }

    trigger.addEventListener("click", function () {
      if (selectOpen && selectOpen.menu === menu) close();
      else open();
    });

    trigger.addEventListener("keydown", function (ev) {
      if (ev.key !== "ArrowDown" && ev.key !== "ArrowUp") return;
      if (selectOpen && selectOpen.menu === menu) return; // the document handler moves
      ev.preventDefault();
      ev.stopPropagation();
      open();
    });

    menu.addEventListener("pointermove", function (ev) {
      var item = ev.target.closest(".select-option");
      if (!item || item.classList.contains("is-disabled")) return;
      setActive(optionEls.indexOf(item));
    });

    menu.addEventListener("click", function (ev) {
      var item = ev.target.closest(".select-option");
      if (!item || item.classList.contains("is-disabled")) return;
      commit(item.dataset.value);
    });

    var dialog = select.closest("dialog");
    if (dialog) dialog.addEventListener("close", close);

    var valueDesc = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value");
    if (valueDesc && valueDesc.get && valueDesc.set) {
      Object.defineProperty(select, "value", {
        configurable: true,
        enumerable: valueDesc.enumerable,
        get: function () { return valueDesc.get.call(select); },
        set: function (value) { valueDesc.set.call(select, value); sync(); }
      });
    }

    var disabledDesc = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "disabled");
    if (disabledDesc && disabledDesc.get && disabledDesc.set) {
      Object.defineProperty(select, "disabled", {
        configurable: true,
        enumerable: disabledDesc.enumerable,
        get: function () { return disabledDesc.get.call(select); },
        set: function (value) { disabledDesc.set.call(select, value); syncDisabled(); }
      });
    }

    select.addEventListener("change", sync);
    sync();
    syncDisabled();
  }

  document.addEventListener("pointerdown", function (ev) {
    if (!selectOpen) return;
    if (selectOpen.wrap.contains(ev.target) || selectOpen.menu.contains(ev.target)) return;
    selectOpen.close();
  }, true);

  document.addEventListener("keydown", function (ev) {
    if (!selectOpen) return;
    if (ev.key === "Escape") {
      ev.preventDefault();
      var control = selectOpen;
      control.close();
      control.trigger.focus();
    } else if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      selectOpen.move(ev.key === "ArrowDown" ? 1 : -1);
    } else if (ev.key === "Home" || ev.key === "End") {
      ev.preventDefault();
      selectOpen.edge(ev.key === "End");
    } else if (ev.key === "Enter" || ev.key === " ") {
      ev.preventDefault();
      selectOpen.commitActive();
    } else if (ev.key === "Tab") {
      selectOpen.close();
    } else if (ev.key.length === 1 && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
      selectOpen.typeahead(ev.key);
    }
  });

  document.addEventListener("scroll", function (ev) {
    if (!selectOpen) return;
    if (selectOpen.menu.contains(ev.target)) return;
    selectOpen.close();
  }, true);

  window.addEventListener("resize", function () {
    if (selectOpen) selectOpen.close();
  });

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
    if (file.size > 32 * 1024 * 1024) {
      toast("That file is larger than the engine's 32 MB input limit; paste it or use Load URL.", true);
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

  function openFileDialog() {
    if (!els.fileInput) return;
    els.fileInput.value = "";
    els.fileInput.click();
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
      el.setAttribute("role", "button");
      el.setAttribute("aria-label", "Show input line " + row.old + " in the source editor");
      el.tabIndex = 0;
      el.addEventListener("click", function () {
        jumpTo(row.old, 1);
      });
      el.addEventListener("keydown", function (ev) {
        if (ev.key !== "Enter" && ev.key !== " ") return;
        ev.preventDefault();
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

  function updateTabScroll() {
    var strip = $("tabs");
    var wrap = $("tabs-wrap");
    if (!strip || !wrap) return;
    var max = Math.max(0, strip.scrollWidth - strip.clientWidth);
    wrap.classList.toggle("can-left", strip.scrollLeft > 2);
    wrap.classList.toggle("can-right", max > 2 && strip.scrollLeft < max - 2);
  }

  function revealTab(name) {
    var strip = $("tabs");
    if (!strip) return;
    var tab = strip.querySelector('.tab[data-tab="' + name + '"]');
    if (!tab || tab.hidden) return;
    var left = tab.offsetLeft;
    var right = left + tab.offsetWidth;
    var viewLeft = strip.scrollLeft;
    var viewRight = viewLeft + strip.clientWidth;
    if (left < viewLeft) strip.scrollLeft = Math.max(0, left - 10);
    else if (right > viewRight) strip.scrollLeft = right - strip.clientWidth + 10;
    updateTabScroll();
  }

  function showTab(name) {
    state.tab = name;
    var tabs = document.querySelectorAll(".tab");
    for (var i = 0; i < tabs.length; i += 1) {
      var on = tabs[i].getAttribute("data-tab") === name;
      tabs[i].classList.toggle("active", on);
      tabs[i].setAttribute("aria-selected", on ? "true" : "false");
      tabs[i].tabIndex = on ? 0 : -1;
    }
    var views = document.querySelectorAll(".view");
    for (var j = 0; j < views.length; j += 1) {
      views[j].classList.toggle("active", views[j].id === "view-" + name);
    }
    revealTab(name);
    placeInk();
    updateTabScroll();
    stagger($("view-" + name));
    if (name === "rename") maybeStartRename();
  }

  function initSplitter() {
    var splitter = $("splitter");
    var work = document.querySelector(".work");
    if (!splitter || !work) return;
    var key = "baka.split.v1";

    function setSplit(pct, persist) {
      pct = Math.max(30, Math.min(70, pct));
      work.style.setProperty("--input-pct", pct.toFixed(2) + "%");
      splitter.setAttribute("aria-valuenow", String(Math.round(pct)));
      if (persist) { try { localStorage.setItem(key, String(pct)); } catch (e) { /* ignore */ } }
    }

    var saved = 46.5;
    try {
      var raw = localStorage.getItem(key);
      if (raw) saved = parseFloat(raw);
    } catch (e) { /* start at the default */ }
    if (isFinite(saved)) setSplit(saved, false);

    var dragging = false;
    splitter.addEventListener("pointerdown", function (ev) {
      if (ev.button !== 0) return;
      dragging = true;
      document.body.classList.add("resizing");
      splitter.setPointerCapture(ev.pointerId);
      ev.preventDefault();
    });
    splitter.addEventListener("pointermove", function (ev) {
      if (!dragging) return;
      var box = work.getBoundingClientRect();
      setSplit(((ev.clientX - box.left) / box.width) * 100, false);
    });
    function stopDrag(ev) {
      if (!dragging) return;
      dragging = false;
      document.body.classList.remove("resizing");
      try { splitter.releasePointerCapture(ev.pointerId); } catch (e) { /* already released */ }
      var now = parseFloat(splitter.getAttribute("aria-valuenow"));
      if (isFinite(now)) setSplit(now, true);
    }
    splitter.addEventListener("pointerup", stopDrag);
    splitter.addEventListener("pointercancel", stopDrag);
    splitter.addEventListener("dblclick", function () { setSplit(46.5, true); });
    splitter.addEventListener("keydown", function (ev) {
      var now = parseFloat(splitter.getAttribute("aria-valuenow"));
      if (!isFinite(now)) now = 46.5;
      var step = ev.shiftKey ? 6 : 2;
      if (ev.key === "ArrowLeft") setSplit(now - step, true);
      else if (ev.key === "ArrowRight") setSplit(now + step, true);
      else if (ev.key === "Home") setSplit(30, true);
      else if (ev.key === "End") setSplit(70, true);
      else return;
      ev.preventDefault();
    });
  }

  /* ---------- status ---------- */

  function setRunning(running, label) {
    state.running = running;
    if (running) setVerdict("running", "Working…", "Running the engine.");
    $("btn-run").disabled = running;
    $("btn-analyze").disabled = running;
    $("btn-stop").hidden = !running;
    $("btn-stop").disabled = false;
    $("btn-verify").disabled = running || !state.report;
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
    if (!state.running) return;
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

  var TOKEN_KEY = "baka.api-token";

  function apiToken() {
    try { return sessionStorage.getItem(TOKEN_KEY) || ""; } catch (e) { return ""; }
  }

  function setApiToken(token) {
    try {
      if (token) sessionStorage.setItem(TOKEN_KEY, token);
      else sessionStorage.removeItem(TOKEN_KEY);
    } catch (e) { /* storage may be disabled; the request still works */ }
  }

  function authHeaders(base) {
    var headers = base || {};
    var token = apiToken();
    if (token) headers["Authorization"] = "Bearer " + token;
    return headers;
  }

  function promptToken() {
    var entered = window.prompt(
      "This BAKA server requires a bearer token. Enter it once for this tab:",
      ""
    );
    if (entered == null) return false;
    entered = entered.trim();
    if (!entered) return false;
    setApiToken(entered);
    return true;
  }

  function apiError(data, status) {
    if (data && data.error && data.error.message) return data.error.message;
    if (data && data.message) return data.message;
    return "request failed (HTTP " + status + ")";
  }

  async function api(path, body, timeoutMs) {
    var ms = timeoutMs || 120000;
    var controller = new AbortController();
    var timer = setTimeout(function () { controller.abort(); }, ms);
    try {
      var send = function () {
        return fetch("/api/v1" + path, {
          method: "POST",
          headers: authHeaders({ "Content-Type": "application/json" }),
          body: JSON.stringify(body || {}),
          signal: controller.signal
        });
      };
      var res = await send();
      if (res.status === 401) {
        if (apiToken()) {
          setApiToken("");
          throw new Error("the API token was rejected; enter it again on the next request");
        }
        if (!promptToken()) throw new Error("this server requires an API token");
        res = await send();
      }
      var data = null;
      try { data = await res.json(); } catch (e) { data = null; }
      if (!res.ok) throw new Error(apiError(data, res.status));
      return data;
    } catch (e) {
      if (e && e.name === "AbortError") {
        throw new Error("the engine did not answer within " + Math.round(ms / 1000) + " s");
      }
      throw e;
    } finally {
      clearTimeout(timer);
    }
  }

  async function apiGet(path, timeoutMs) {
    var ms = timeoutMs || 30000;
    var controller = new AbortController();
    var timer = setTimeout(function () { controller.abort(); }, ms);
    try {
      var send = function () {
        return fetch("/api/v1" + path, {
          headers: authHeaders(),
          signal: controller.signal
        });
      };
      var res = await send();
      if (res.status === 401) {
        if (apiToken()) {
          setApiToken("");
          throw new Error("the API token was rejected; enter it again on the next request");
        }
        if (!promptToken()) throw new Error("this server requires an API token");
        res = await send();
      }
      var data = null;
      try { data = await res.json(); } catch (e) { data = null; }
      if (!res.ok) throw new Error(apiError(data, res.status));
      return data;
    } catch (e) {
      if (e && e.name === "AbortError") {
        throw new Error("the engine did not answer within " + Math.round(ms / 1000) + " s");
      }
      throw e;
    } finally {
      clearTimeout(timer);
    }
  }

  var STEP_MIN = 1000;
  var STEP_MAX = 500000000;
  var STEP_POS_MAX = 1000;

  // The slider is logarithmic: equal travel multiplies the budget by a
  // constant, so the low end stays precise while the high end reaches the
  // engine cap without a second control. 1,000 .. 500,000,000.
  function stepsFromSlider(pos) {
    pos = Math.max(0, Math.min(STEP_POS_MAX, Number(pos) || 0));
    if (pos >= STEP_POS_MAX) return STEP_MAX;
    var raw = STEP_MIN * Math.pow(STEP_MAX / STEP_MIN, pos / STEP_POS_MAX);
    var unit = raw >= 1e8 ? 1e6 : raw >= 1e6 ? 1e5 : raw >= 1e4 ? 1e3 : 100;
    return Math.max(STEP_MIN, Math.min(STEP_MAX, Math.round(raw / unit) * unit));
  }

  function sliderFromSteps(steps) {
    var n = Math.max(STEP_MIN, Math.min(STEP_MAX, Number(steps) || STEP_MIN));
    if (n >= STEP_MAX) return STEP_POS_MAX;
    var pos = Math.log(n / STEP_MIN) / Math.log(STEP_MAX / STEP_MIN) * STEP_POS_MAX;
    return Math.max(0, Math.min(STEP_POS_MAX, Math.round(pos)));
  }

  function formatSteps(steps) {
    if (steps >= STEP_MAX) return "\u221e";
    if (steps >= 1e6) return (steps / 1e6).toFixed(steps >= 1e7 ? 0 : 1).replace(/\.0$/, "") + "M";
    if (steps >= 1e3) return (steps / 1e3).toFixed(steps >= 1e4 ? 0 : 1).replace(/\.0$/, "") + "K";
    return String(steps);
  }

  function updateStepSlider() {
    var pos = Number($("opt-steps").value) || 0;
    var steps = stepsFromSlider(pos);
    var value = $("opt-steps-value");
    value.textContent = formatSteps(steps);
    value.title = steps.toLocaleString("en-US") + " interpreted steps per sandbox run";
    value.classList.toggle("inf", steps >= STEP_MAX);
    var input = $("opt-steps");
    input.setAttribute("aria-valuetext", steps >= STEP_MAX
      ? "unbounded, the 500,000,000-step engine cap"
      : steps.toLocaleString("en-US") + " steps per sandbox run");
    input.style.setProperty("--heat", String(pos / STEP_POS_MAX));
    var rail = input.parentNode;
    rail.style.setProperty("--fill", (pos / STEP_POS_MAX * 100) + "%");
    rail.classList.toggle("inf", steps >= STEP_MAX);
  }

  function collectOptions() {
    return {
      mode: $("opt-mode").value,
      dialect: $("opt-dialect").value,
      verify: $("opt-verify").checked,
      differential: $("opt-verify").checked && $("opt-differential").checked,
      analysis: $("opt-analysis").checked,
      evaluate_calls: $("opt-evaluate").checked,
      closed_region: $("opt-region").checked,
      inline: $("opt-inline").checked,
      handler_summary: $("opt-handlers").checked,
      unroll: $("opt-unroll").checked,
      whole_program: $("opt-whole").checked,
      blank_lines: $("opt-blank").checked,
      emit_types: $("opt-types").checked,
      dynamic: $("opt-dynamic").checked,
      dynamic_depth: Math.max(0, Math.min(4, Number($("opt-depth").value) || 0)),
      place_id: Math.max(0, Math.floor(Number($("opt-place-id").value) || 0)),
      game_id: Math.max(0, Math.floor(Number($("opt-game-id").value) || 0)),
      fallback_on_mismatch: $("opt-fallback").checked,
      indent: Number($("opt-indent").value) || 2,
      max_rounds: Math.max(1, Math.min(64, Number($("opt-rounds").value) || 16)),
      compare_profiles: Math.max(1, Math.min(16, Number($("opt-profiles").value) || 5)),
      max_steps: stepsFromSlider($("opt-steps").value),
      verify_case_ms: Math.max(100, Math.min(60000, Number($("opt-verify-ms").value) || 4000))
    };
  }

  /* ---------- jobs ---------- */

  async function startJob(kind) {
    if (state.running) return;
    var source = els.source.value;
    if (!source.trim()) { toast("Paste a script first.", true); return; }
    state.input = source;
    state.trace = null;
    state.jobStarted = Date.now();
    state.pollFailures = 0;
    state.runSeq += 1;
    state.jobId = null;
    prepareRun(kind);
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
    var seq = state.runSeq;
    // EventSource cannot attach the Authorization header, so a token-protected
    // server uses the polling path, which goes through apiGet().
    if (apiToken()) {
      pollJob(id, kind);
      return;
    }
    var es = new EventSource("/api/v1/jobs/" + encodeURIComponent(id) + "/events");
    state.es = es;
    es.addEventListener("progress", function (ev) {
      if (seq !== state.runSeq || !state.running) return;
      try { setProgress(JSON.parse(ev.data)); } catch (e) { /* ignore malformed frame */ }
    });
    es.addEventListener("result", function (ev) {
      if (seq !== state.runSeq || !state.running) return;
      var snapshot = null;
      try { snapshot = JSON.parse(ev.data); } catch (e) { snapshot = null; }
      closeStreams();
      if (snapshot) complete(snapshot, kind);
      else fail("the engine returned an unreadable result");
    });
    es.addEventListener("failed", function (ev) {
      if (seq !== state.runSeq || !state.running) return;
      var snapshot = null;
      try { snapshot = JSON.parse(ev.data); } catch (e) { snapshot = null; }
      closeStreams();
      fail(snapshot && snapshot.error ? snapshot.error : "the engine reported a failure");
    });
    es.addEventListener("cancelled", function (ev) {
      if (seq !== state.runSeq || !state.running) return;
      var snapshot = null;
      try { snapshot = JSON.parse(ev.data); } catch (e) { snapshot = null; }
      closeStreams();
      fail(snapshot && snapshot.error ? snapshot.error : "the job was cancelled");
    });
    es.onerror = function () {
      if (seq !== state.runSeq || !state.running) return;
      es.close();
      state.es = null;
      pollJob(id, kind);
    };
  }

  function pollJob(id, kind) {
    if (state.poll) clearInterval(state.poll);
    var seq = state.runSeq;
    state.poll = setInterval(async function () {
      if (seq !== state.runSeq) { clearInterval(state.poll); state.poll = null; return; }
      if (!state.running) { clearInterval(state.poll); state.poll = null; return; }
      if (state.pollBusy) return;
      if (state.jobStarted && Date.now() - state.jobStarted > 30 * 60 * 1000) {
        clearInterval(state.poll);
        state.poll = null;
        fail("the job did not finish within 30 minutes");
        return;
      }
      state.pollBusy = true;
      try {
        var snapshot = await apiGet("/jobs/" + encodeURIComponent(id), 15000);
        if (seq !== state.runSeq || !state.running) return;
        state.pollFailures = 0;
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
        } else if (snapshot.state === "cancelled") {
          clearInterval(state.poll);
          state.poll = null;
          fail(snapshot.error || "the job was cancelled");
        }
      } catch (e) {
        if (seq !== state.runSeq || !state.running) return;
        // A single slow poll is not a failed job; the SSE stream may still
        // deliver the result.
        state.pollFailures = (state.pollFailures || 0) + 1;
        if (state.pollFailures >= 5) {
          clearInterval(state.poll);
          state.poll = null;
          fail(e.message);
        }
      } finally {
        state.pollBusy = false;
      }
    }, 350);
  }

  function closeStreams() {
    if (state.es) { state.es.close(); state.es = null; }
    if (state.poll) { clearInterval(state.poll); state.poll = null; }
    state.pollBusy = false;
  }

  /* Clear evidence that belongs to the previous run, so a new analysis can
     never be read against an old reconstruction's verification tab. */
  function prepareRun(kind) {
    state.verification = null;
    // Diagnostics describe one run. Keeping the previous run's list visible
    // while the next one executes presents stale errors as if they were current.
    renderDiagnostics(null);
    els.verifyBody.innerHTML = "";
    els.verifyEmpty.style.display = "flex";
    els.verifyEmpty.innerHTML = "<p>No verification yet</p>";
  }

  function firstDiagnostic(bag) {
    var items = (bag && bag.items) ? bag.items : [];
    return items.length ? items[0].message : "";
  }

  function fail(message) {
    state.jobId = null;
    closeStreams();
    setVerdict("error", "Failed", message);
    setRunning(false);
    finishStatus("Failed — " + message, "warn");
    toast(message, true);
    els.progressBar.style.width = "0%";
  }

  function stopWaiting() {
    if (!state.running) return;
    var id = state.jobId;
    state.jobId = null;
    state.runSeq += 1;
    closeStreams();
    setRunning(false);
    if (id) {
      // Ask the server to stop, not merely to ignore the stream. A queued job
      // is cancelled immediately; a running reconstruction stops at its next
      // stage boundary and never returns a partial result.
      api("/jobs/" + encodeURIComponent(id) + "/cancel", {}).then(function () {
        toast("Cancellation requested. The engine stops at its next stage boundary.");
      }).catch(function () {
        toast("Stopped waiting. The job may still finish in the background.", true);
      });
      setVerdict("unverified", "Cancellation requested", "The engine stops at its next stage boundary; no result will be shown.");
      finishStatus("Cancellation requested · the job stops at its next stage boundary", "warn");
      return;
    }
    setVerdict("unverified", "Stopped waiting", "The engine may still finish this job in the background.");
    finishStatus("Stopped waiting · the job may finish in the background", "warn");
    toast("Stopped waiting. The engine may still finish this job in the background.");
  }

  function complete(snapshot, kind) {
    state.jobId = null;
    setRunning(false);
    if (snapshot.state === "error") { fail(snapshot.error || "job failed"); return; }
    if (kind === "analyze") {
      var outcome = snapshot.result || null;
      var failed = snapshot.ok === false || (outcome && outcome.ok === false);
      renderAnalysis(outcome);
      if (failed) {
        var message = firstDiagnostic(outcome && outcome.diagnostics) || snapshot.error || "the analyser could not process this input";
        setVerdict("error", "Analysis failed", message);
        finishStatus("Analysis failed - " + message, "warn");
        showTab("diagnostics");
        toast(message, true);
        return;
      }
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
    updateTabScroll();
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
    state.reportInput = state.input || "";
    state.verification = report.verification || null;
    $("btn-verify").disabled = false;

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
    els.analysisBody.innerHTML = "";
    var m = report.metrics_before;
    var after = report.metrics_after;
    // Timing and transform evidence belongs to this reconstruction even when
    // the initial analysis was disabled, so the placeholder never covers it.
    els.analysisEmpty.style.display = "none";

    if (m) {
      var metrics = document.createElement("div");
      metrics.className = "metrics";
      metrics.appendChild(metric("Functions", fmtNum(m.functions ? m.functions.length : 0)));
      metrics.appendChild(metric("Lines", fmtNum(m.lines)));
      metrics.appendChild(metric("Statements", fmtNum(m.statements)));
      metrics.appendChild(metric("Expressions", fmtNum(m.expressions)));
      metrics.appendChild(metric("Branches", fmtNum(m.branches)));
      metrics.appendChild(metric("Loops", fmtNum(m.loops)));
      metrics.appendChild(metric("Calls", fmtNum(m.calls)));
      metrics.appendChild(metric("Strings", fmtNum(m.string_literals)));
      metrics.appendChild(metric("Depth", fmtNum(m.max_depth)));
      metrics.appendChild(metric("Cyclomatic", fmtNum(m.cyclomatic)));
      metrics.appendChild(metric("Score", fmtNum(m.obfuscation_score) + "/100", true));
      if (after) {
        metrics.appendChild(metric("After", fmtNum(after.statements) + " stmts", true));
      }
      els.analysisBody.appendChild(metrics);
    }

    if (report.transform && report.transform.total_changes > 0) {
      var t = section("Reconstruction");
      var kv = document.createElement("dl");
      kv.className = "kv";
      addKv(kv, "Changes", fmtNum(report.transform.total_changes));
      addKv(kv, "Rounds", fmtNum(report.transform.rounds));
      addKv(kv, "Dispatchers", fmtNum(report.transform.unflattened_dispatchers));
      addKv(kv, "Decoded calls", fmtNum(report.transform.evaluated_calls));
      addKv(kv, "Inlined sites", fmtNum(report.transform.inlined_sites));
      addKv(kv, "Handler sites", fmtNum(report.transform.handler_sites));
      addKv(kv, "Removed statements", fmtNum(report.transform.removed_statements));
      addKv(kv, "Folded branches", fmtNum(report.transform.folded_branches));
      addKv(kv, "Substituted values", fmtNum(report.transform.substituted_values));
      addKv(kv, "Recovered blocks", fmtNum(report.transform.recovered_blocks));
      addKv(kv, "Folded table reads", fmtNum(report.transform.folded_table_reads));
      addKv(kv, "Unrolled loops", fmtNum(report.transform.unrolled_loops));
      addKv(kv, "Unrolled iterations", fmtNum(report.transform.unrolled_iterations));
      if (report.transform.lifted_vms > 0) {
        addKv(kv, "Lifted VMs", fmtNum(report.transform.lifted_vms));
        addKv(kv, "Lifted instructions", fmtNum(report.transform.lifted_instructions));
      }
      if (report.transform.evaluated_regions > 0) {
        addKv(kv, "Folded regions", fmtNum(report.transform.evaluated_regions));
      }
      if (report.transform.evaluated_programs > 0) {
        addKv(kv, "Evaluated programs", fmtNum(report.transform.evaluated_programs));
      }
      if (report.transform.passes && report.transform.passes.length) {
        var passRow = document.createElement("div");
        passRow.className = "kv-row";
        var passLabel = document.createElement("span");
        passLabel.className = "label";
        passLabel.textContent = "passes";
        passRow.appendChild(passLabel);
        var passChips = document.createElement("div");
        passChips.className = "chips";
        report.transform.passes.forEach(function (p) {
          var chip = document.createElement("span");
          chip.className = "chip";
          chip.textContent = p[0] + " ×" + p[1];
          passChips.appendChild(chip);
        });
        passRow.appendChild(passChips);
        kv.appendChild(passRow);
      }
      t.appendChild(kv);
      els.analysisBody.appendChild(t);
    }

    if (report.timings) {
      var times = section("Timings");
      var tkv = document.createElement("dl");
      tkv.className = "kv";
      addKv(tkv, "Parse", fmtMs(report.timings.parse_ms));
      addKv(tkv, "Analyze", fmtMs(report.timings.analyze_ms));
      addKv(tkv, "Transform", fmtMs(report.timings.transform_ms));
      addKv(tkv, "Codegen", fmtMs(report.timings.codegen_ms));
      if (report.timings.rename_ms) addKv(tkv, "Naming", fmtMs(report.timings.rename_ms));
      addKv(tkv, "Verify", fmtMs(report.timings.verify_ms));
      addKv(tkv, "Total", fmtMs(report.timings.total_ms));
      times.appendChild(tkv);
      els.analysisBody.appendChild(times);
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
        var bits = [];
        if (finding.kind) bits.push(finding.kind);
        if (finding.line) bits.push("line " + finding.line);
        if (bits.length) {
          var meta = document.createElement("div");
          meta.className = "meta";
          meta.textContent = bits.join(" · ");
          body.appendChild(meta);
        }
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

    if (report.fallback_used) {
      var fallback = document.createElement("div");
      fallback.className = "finding";
      var fsev = document.createElement("span");
      fsev.className = "sev warning";
      fsev.textContent = "fallback";
      fallback.appendChild(fsev);
      var fbody = document.createElement("div");
      var ftitle = document.createElement("div");
      ftitle.className = "finding-title";
      ftitle.textContent = "The faithful reprint was used";
      fbody.appendChild(ftitle);
      var fdetail = document.createElement("div");
      fdetail.className = "finding-detail";
      fdetail.textContent = "At least one proven rewrite changed behaviour under verification, so that rewrite was rejected and the input was preserved.";
      fbody.appendChild(fdetail);
      fallback.appendChild(fbody);
      els.analysisBody.appendChild(fallback);
    }

    if (report.notes && report.notes.length) {
      var notes = section("Notes");
      var ul = document.createElement("ul");
      ul.className = "note-list";
      report.notes.forEach(function (note) {
        var li = document.createElement("li");
        li.textContent = note;
        ul.appendChild(li);
      });
      notes.appendChild(ul);
      els.analysisBody.appendChild(notes);
    } else if (!m && !(report.transform && report.transform.total_changes > 0)) {
      var hint = document.createElement("div");
      hint.className = "meta";
      hint.textContent = "Initial analysis was disabled, so only the reconstruction evidence above is available.";
      els.analysisBody.appendChild(hint);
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
      var details = [];
      if (chunk.capabilities) {
        chunk.capabilities.forEach(function (cap) {
          details.push(cap.api + (cap.line ? ":" + cap.line : "") + " (" + cap.severity + ")");
        });
      }
      if (chunk.endpoints) {
        chunk.endpoints.forEach(function (ep) {
          details.push(ep.kind + " " + ep.value + (ep.line ? ":" + ep.line : ""));
        });
      }
      if (details.length) {
        var detailRow = document.createElement("tr");
        var detailCell = document.createElement("td");
        detailCell.colSpan = 5;
        detailCell.className = "risk-sub";
        detailCell.style.paddingLeft = (10 + depth * 16) + "px";
        detailCell.textContent = details.join(" · ");
        detailRow.appendChild(detailCell);
        tbody.appendChild(detailRow);
      }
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
    state.analysisOutcome = outcome;
    var report = outcome.report;
    els.analysisEmpty.style.display = "none";
    els.analysisBody.innerHTML = "";

    var m = report.metrics;
    var metrics = document.createElement("div");
    metrics.className = "metrics";
    metrics.appendChild(metric("Functions", fmtNum(report.functions.length)));
    metrics.appendChild(metric("Lines", fmtNum(report.lines)));
    metrics.appendChild(metric("Statements", fmtNum(m.statements)));
    metrics.appendChild(metric("Expressions", fmtNum(m.expressions)));
    metrics.appendChild(metric("Branches", fmtNum(m.branches)));
    metrics.appendChild(metric("Loops", fmtNum(m.loops)));
    metrics.appendChild(metric("Calls", fmtNum(m.calls)));
    metrics.appendChild(metric("Depth", fmtNum(m.max_depth)));
    metrics.appendChild(metric("Cyclomatic", fmtNum(m.cyclomatic)));
    metrics.appendChild(metric("Strings", fmtNum(report.literals.distinct_strings)));
    metrics.appendChild(metric("Literal bytes", fmtNum(report.literals.string_bytes)));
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
        var bits = [];
        if (finding.kind) bits.push(finding.kind);
        if (finding.line) bits.push("line " + finding.line);
        if (bits.length) {
          var meta = document.createElement("div");
          meta.className = "meta";
          meta.textContent = bits.join(" · ");
          body.appendChild(meta);
        }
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

  function caseOutcomeBlock(title, outcome) {
    var box = document.createElement("div");
    box.className = "case-block";
    var h = document.createElement("h4");
    h.textContent = title;
    box.appendChild(h);
    var kv = document.createElement("dl");
    kv.className = "kv";
    addKv(kv, "Status", outcome.status || "-");
    addKv(kv, "Returns", (outcome.returns && outcome.returns.length) ? outcome.returns.join(" | ") : "-");
    if (outcome.output && outcome.output.length) addKv(kv, "Output", outcome.output.join(" | "));
    if (outcome.error) addKv(kv, "Error", outcome.error);
    addKv(kv, "Steps", fmtNum(outcome.steps));
    if (outcome.simulated && outcome.simulated.length) addKv(kv, "Simulated", outcome.simulated.join(", "));
    if (outcome.unsupported && outcome.unsupported.length) addKv(kv, "Unsupported", outcome.unsupported.join(", "));
    box.appendChild(kv);
    return box;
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
      p2.textContent = "Run Verify against input, or reconstruct again with Verify enabled.";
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
    addKv(kv, "Re-lowered", v.relowered ? "yes" : "no");
    addKv(kv, "Printer fixed point", v.printer_fixed_point ? "yes" : "no");
    addKv(kv, "Cases", v.matched_cases + " matched · " + v.mismatched_cases + " mismatched · " + v.inconclusive_cases + " inconclusive");
    if (v.reparse_error) addKv(kv, "Reparse error", v.reparse_error);
    if (v.relower_error) addKv(kv, "Relower error", v.relower_error);
    if (v.roundtrip_note) addKv(kv, "Round trip", v.roundtrip_note);
    els.verifyBody.appendChild(kv);

    if (v.findings && v.findings.length) {
      var findings = section("Verification findings");
      v.findings.forEach(function (finding) {
        var item = document.createElement("div");
        item.className = "finding";
        var sev = document.createElement("span");
        sev.className = "sev " + (finding.severity === "error" ? "error" : (finding.severity === "warning" ? "warning" : "info"));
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
        findings.appendChild(item);
      });
      els.verifyBody.appendChild(findings);
    }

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

    if (v.cases && v.cases.length) {
      var evidence = section("Case evidence");
      v.cases.forEach(function (c) {
        var label = document.createElement("div");
        label.className = "risk-sub";
        label.style.marginTop = "10px";
        label.textContent = c.profile
          + (c.varargs && c.varargs.length ? " (" + c.varargs.join(", ") + ")" : "")
          + " · " + c.verdict + (c.detail ? " · " + c.detail : "");
        evidence.appendChild(label);
        evidence.appendChild(caseOutcomeBlock("Original", c.original || {}));
        evidence.appendChild(caseOutcomeBlock("Output", c.transformed || {}));
      });
      els.verifyBody.appendChild(evidence);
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

  function appendDynamicChunks(container, chunks, counter) {
    (chunks || []).forEach(function (chunk) {
      counter.value += 1;
      var index = counter.value;
      container.appendChild(chunkCard(chunk.code || "", index, chunkMeta(chunk)));
      if (chunk.recovery_error) {
        var problem = document.createElement("p");
        problem.className = "dim";
        problem.textContent = "Chunk " + index + " could not be reconstructed: " + chunk.recovery_error;
        container.appendChild(problem);
      }
      if (chunk.recovered) {
        counter.value += 1;
        var rec = chunk.recovered;
        var t = rec.transform || {};
        var meta = "reconstruction of chunk " + index + " · " + (rec.status || "?") + " · "
          + (rec.output_lines || 0) + " lines · " + fmtNum(t.total_changes || 0) + " rewrites"
          + (rec.ok ? "" : " · output not confirmed");
        container.appendChild(chunkCard(rec.code || "", counter.value, meta));
        if (rec.dynamic && rec.dynamic.length) appendDynamicChunks(container, rec.dynamic, counter);
      }
    });
  }

  function defaultRuntimeSub() {
    return "Runs the input in the sandbox and records calls, globals, output and every text chunk passed to load or loadstring.";
  }

  function renderRuntime(report, trace) {
    var chunks = [];
    if (report && report.dynamic) chunks = chunks.concat(report.dynamic);
    var traceChunks = trace && trace.trace && trace.trace.chunks ? trace.trace.chunks : [];
    var body = els.runtimeBody;
    body.innerHTML = "";
    var total = chunks.length + traceChunks.length;
    els.countRuntime.textContent = total ? String(total) : "";
    if (!trace) {
      $("runtime-sub").textContent = defaultRuntimeSub();
    }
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
        addKv(kv, "Returns", fmtNum(t.counters.returns));
        addKv(kv, "Globals", fmtNum(t.counters.global_reads) + " reads · " + fmtNum(t.counters.global_writes) + " writes");
        addKv(kv, "Table writes", fmtNum(t.counters.table_writes));
        addKv(kv, "Table nil reads", fmtNum(t.counters.table_reads || 0));
        addKv(kv, "Allocated", fmtNum(t.counters.strings) + " strings · " + fmtNum(t.counters.tables) + " tables · " + fmtNum(t.counters.closures) + " closures");
        addKv(kv, "Errors", fmtNum(t.counters.errors));
        addKv(kv, "Yields", fmtNum(t.counters.yields));
        addKv(kv, "Chunks", String(t.chunks.length) + (t.chunks_truncated ? " · capped" : ""));
      }
      head.appendChild(kv);
      body.appendChild(head);

      if (trace.notes && trace.notes.length) {
        var notes = section("Sandbox notes");
        var nul = document.createElement("ul");
        nul.className = "note-list";
        trace.notes.forEach(function (note) {
          var li = document.createElement("li");
          li.textContent = note;
          nul.appendChild(li);
        });
        notes.appendChild(nul);
        body.appendChild(notes);
      }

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
        // The sandbox reports a 1-based line and byte column plus the call
        // stack. A minified program keeps every statement on one line, so the
        // column is often the only locator; the GUI used to drop all three.
        var locator = "";
        if (trace.error_line != null && trace.error_line > 0) {
          locator = "line " + trace.error_line;
          if (trace.error_column != null && trace.error_column > 0) {
            locator += ", column " + trace.error_column;
          }
        }
        p.textContent = trace.error + (locator ? " (" + locator + ")" : "");
        err.appendChild(p);
        if (trace.traceback && trace.traceback.length) {
          var tb = document.createElement("ul");
          tb.className = "note-list";
          trace.traceback.forEach(function (frame) {
            var li = document.createElement("li");
            li.textContent = "at " + frame;
            tb.appendChild(li);
          });
          err.appendChild(tb);
        }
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
        table.innerHTML = "<thead><tr><th>Kind</th><th>Line</th><th>Depth</th><th>Detail</th></tr></thead>";
        var tbody = document.createElement("tbody");
        var start = Math.max(0, t.events.length - 200);
        t.events.slice(start).forEach(function (ev) {
          var tr = document.createElement("tr");
          [ev.kind, ev.line ? String(ev.line) : "-", ev.depth == null ? "-" : String(ev.depth), ev.detail].forEach(function (value, index) {
            var td = document.createElement("td");
            if (index === 1 || index === 2) td.className = "num";
            td.textContent = value;
            tr.appendChild(td);
          });
          tbody.appendChild(tr);
        });
        table.appendChild(tbody);
        wrap.appendChild(table);
        evs.appendChild(wrap);
        if (start > 0) {
          var more = document.createElement("p");
          more.className = "dim";
          more.textContent = start + " earlier events not shown; the log keeps the events closest to the end of the run.";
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
      var counter = { value: 0 };
      appendDynamicChunks(cs, chunks, counter);
      traceChunks.forEach(function (chunk) {
        counter.value += 1;
        cs.appendChild(chunkCard(chunk.text || "", counter.value, chunkMeta(chunk)));
      });
      body.appendChild(cs);
    }
  }

  async function runTrace() {
    if (state.running) return;
    var source = els.source.value;
    if (!source.trim()) { toast("Paste a script first.", true); return; }
    state.input = source;
    // A trace is a synchronous request, not a cancellable job. Clear the id so
    // "Stop waiting" cannot cancel a previous job that is still retained.
    state.jobId = null;
    var seq = ++state.runSeq;
    setRunning(true, "tracing");
    try {
      var level = $("trace-level").value === "summary" ? "summary" : "full";
      var cap = parseInt($("trace-cap").value, 10);
      if (!isFinite(cap)) cap = 20000;
      cap = Math.max(64, Math.min(2000000, Math.floor(cap)));
      var trace = await api("/run", {
        source: source,
        options: {
          trace: level,
          trace_cap: cap,
          analysis: false,
          place_id: Math.max(0, Math.floor(Number($("opt-place-id").value) || 0)),
          game_id: Math.max(0, Math.floor(Number($("opt-game-id").value) || 0))
        }
      }, 600000);
      if (seq !== state.runSeq) return;
      state.trace = trace;
      renderRuntime(null, trace);
      setRunning(false);
      var ok = trace.status === "completed";
      var t = trace.trace || {};
      var bits = ["level " + (t.level || level), fmtNum(t.events ? t.events.length : 0) + " events"];
      if (t.truncated) bits.push("event cap reached");
      if (t.chunks_truncated) bits.push("chunk cap reached");
      $("runtime-sub").textContent = bits.join(" · ") + ". The sandbox ran the input and recorded what it built; this is evidence, not a rewrite.";
      setVerdict(ok ? "verified" : "unverified", "Traced",
        ok ? "The sandbox ran the input and captured its environment log." : "The sandbox stopped before normal completion.");
      finishStatus("Trace complete · " + fmtNum(trace.steps) + " steps", ok ? "ok" : "warn");
      showTab("runtime");
    } catch (e) {
      if (seq !== state.runSeq) return;
      fail(e.message);
    }
  }

  /* ---------- capabilities ---------- */

  async function openCapabilities() {
    var dialog = $("cap-dialog");
    var list = $("cap-list");
    var meta = $("cap-meta");
    list.textContent = "Loading…";
    meta.innerHTML = "";
    try {
      var caps = await apiGet("/capabilities");
      list.innerHTML = "";
      var facts = [];
      if (caps.formats && caps.formats.length) facts.push("Input formats: " + caps.formats.join(", "));
      if (caps.limits) {
        facts.push("Source limit: " + fmtBytes(caps.limits.max_source_bytes)
          + " · request limit: " + fmtBytes(caps.limits.max_request_bytes)
          + " · fetch limit: " + fmtBytes(caps.limits.max_fetch_bytes));
      }
      if (facts.length) {
        var fact = document.createElement("p");
        fact.className = "dim";
        fact.textContent = facts.join(" ");
        meta.appendChild(fact);
      }
      if (caps.notes && caps.notes.length) {
        var ul = document.createElement("ul");
        ul.className = "note-list";
        caps.notes.forEach(function (note) {
          var li = document.createElement("li");
          li.textContent = note;
          ul.appendChild(li);
        });
        meta.appendChild(ul);
      }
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
    line.textContent = "Downloading BAKA " + (updateInfo ? updateInfo.latest : "") + " and verifying its SHA-256…";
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
      var source = els.source.value;
      var payload = {
        filename: els.filename.value,
        options: collectOptions(),
        traceLevel: $("trace-level").value,
        traceCap: $("trace-cap").value
      };
      // A local-storage quota is far smaller than the engine limit. Persist the
      // editor only when the whole text fits; never store a silently truncated
      // tail, which would look like a complete script after a reload.
      if (source.length <= 4 * 1024 * 1024) {
        payload.source = source;
      } else {
        payload.sourceOmitted = true;
      }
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
      if (payload.traceLevel) $("trace-level").value = payload.traceLevel;
      if (payload.traceCap) $("trace-cap").value = payload.traceCap;
      var o = payload.options || {};
      if (o.mode) $("opt-mode").value = o.mode;
      if (o.dialect) $("opt-dialect").value = o.dialect;
      if (typeof o.verify === "boolean") $("opt-verify").checked = o.verify;
      if (typeof o.differential === "boolean") $("opt-differential").checked = o.differential;
      if (typeof o.analysis === "boolean") $("opt-analysis").checked = o.analysis;
      if (typeof o.evaluate_calls === "boolean") $("opt-evaluate").checked = o.evaluate_calls;
      if (typeof o.closed_region === "boolean") $("opt-region").checked = o.closed_region;
      if (typeof o.inline === "boolean") $("opt-inline").checked = o.inline;
      if (typeof o.handler_summary === "boolean") $("opt-handlers").checked = o.handler_summary;
      if (typeof o.unroll === "boolean") $("opt-unroll").checked = o.unroll;
      if (typeof o.whole_program === "boolean") $("opt-whole").checked = o.whole_program;
      if (typeof o.blank_lines === "boolean") $("opt-blank").checked = o.blank_lines;
      if (typeof o.emit_types === "boolean") $("opt-types").checked = o.emit_types;
      if (typeof o.dynamic === "boolean") $("opt-dynamic").checked = o.dynamic;
      if (typeof o.dynamic_depth === "number") $("opt-depth").value = String(o.dynamic_depth);
      if (typeof o.place_id === "number") $("opt-place-id").value = String(o.place_id);
      if (typeof o.game_id === "number") $("opt-game-id").value = String(o.game_id);
      if (typeof o.fallback_on_mismatch === "boolean") $("opt-fallback").checked = o.fallback_on_mismatch;
      if (typeof o.indent === "number") $("opt-indent").value = String(o.indent);
      if (typeof o.max_rounds === "number") $("opt-rounds").value = String(o.max_rounds);
      if (typeof o.compare_profiles === "number") $("opt-profiles").value = String(o.compare_profiles);
      if (typeof o.max_steps === "number") $("opt-steps").value = String(sliderFromSteps(o.max_steps));
      if (typeof o.verify_case_ms === "number") $("opt-verify-ms").value = String(o.verify_case_ms);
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
    if (name === "about" && !state.mobile) checkUpdate(false, false);
  }

  function openSettings(tab) {
    showSettingsTab(tab || "general");
    $("settings-dialog").showModal();
    requestAnimationFrame(function () {
      var body = $("settings-dialog").querySelector(".settings-body");
      if (body) body.focus({ preventScroll: true });
    });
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

  var windowFailAt = 0;

  function windowAction(path) {
    return fetch("/api/v1" + path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{}"
    }).then(function (res) {
      if (!res.ok) throw new Error("window action failed");
      return res;
    }).catch(function () {
      // A drag gesture can call this dozens of times; report the failure once
      // per burst instead of flooding the toast area.
      if (Date.now() - windowFailAt > 5000) {
        windowFailAt = Date.now();
        toast("The window action failed.", true);
      }
    });
  }

  function setMaxIcon() {
    var icon = $("win-max-icon");
    var use = icon ? icon.querySelector("use") : null;
    if (!use) return;
    use.setAttribute("href", state.maximized ? "#i-restore" : "#i-max");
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
  $("btn-stop").addEventListener("click", stopWaiting);
  $("btn-trace").addEventListener("click", function () { runTrace(); });

  var tabs = document.querySelectorAll(".tab");
  for (var t = 0; t < tabs.length; t += 1) {
    tabs[t].addEventListener("click", function (ev) {
      showTab(ev.currentTarget.getAttribute("data-tab"));
    });
  }

  var tabsEl = $("tabs");
  if (tabsEl) {
    tabsEl.addEventListener("scroll", updateTabScroll, { passive: true });
    tabsEl.addEventListener("wheel", function (ev) {
      if (tabsEl.scrollWidth <= tabsEl.clientWidth + 1) return;
      if (Math.abs(ev.deltaY) <= Math.abs(ev.deltaX)) return;
      ev.preventDefault();
      tabsEl.scrollLeft += ev.deltaY;
    }, { passive: false });
    tabsEl.addEventListener("keydown", function (ev) {
      var list = Array.prototype.slice.call(document.querySelectorAll(".tab")).filter(function (tab) {
        return !tab.hidden;
      });
      var current = list.indexOf(document.activeElement);
      if (current === -1) return;
      var next = current;
      if (ev.key === "ArrowRight") next = (current + 1) % list.length;
      else if (ev.key === "ArrowLeft") next = (current - 1 + list.length) % list.length;
      else if (ev.key === "Home") next = 0;
      else if (ev.key === "End") next = list.length - 1;
      else return;
      ev.preventDefault();
      list[next].focus();
      showTab(list[next].getAttribute("data-tab"));
    });
    window.addEventListener("resize", updateTabScroll);
    requestAnimationFrame(updateTabScroll);
  }

  function downloadFile(name, text, type) {
    // Android WebView has no download manager for Blob URLs, so the native
    // launcher exposes a bridge that writes the export to Downloads.
    if (window.BakaAndroid && typeof window.BakaAndroid.save === "function") {
      var saved = false;
      try {
        saved = window.BakaAndroid.save(name, type || "application/octet-stream", text) === true;
      } catch (e) {
        saved = false;
      }
      toast(saved ? "Saved " + name + " to Downloads." : "Could not save " + name + ".", !saved);
      return;
    }
    var blob = new Blob([text], { type: type || "text/plain;charset=utf-8" });
    var url = URL.createObjectURL(blob);
    var a = document.createElement("a");
    a.href = url;
    a.download = name;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    setTimeout(function () { URL.revokeObjectURL(url); }, 2000);
  }

  function baseFilename() {
    var name = els.filename.value || "recovered";
    return name.replace(/\.[a-z0-9]+$/i, "") || "recovered";
  }

  /* ---------- sharing and issue reports ---------- */

  function savePref(key, value) {
    try { localStorage.setItem(key, value); } catch (e) { /* storage may be disabled */ }
  }

  function loadPref(key) {
    try { return localStorage.getItem(key) || ""; } catch (e) { return ""; }
  }

  function utf8Bytes(text) {
    try { return new TextEncoder().encode(text).length; } catch (e) { return text.length; }
  }

  /* Open a link in the system browser. The desktop shell and the Android
     package each expose their own bridge; a plain browser tab is the fallback.
     Every target was validated by the local engine before it reaches here. */
  async function openExternal(url) {
    if (window.BakaAndroid && typeof window.BakaAndroid.open === "function") {
      try {
        if (window.BakaAndroid.open(url) === true) return true;
      } catch (e) { /* fall through to the desktop path */ }
    }
    if (state.desktop) {
      try {
        var result = await api("/window/open", { url: url }, 15000);
        return !!(result && result.opened);
      } catch (e) {
        return false;
      }
    }
    var opened = null;
    try { opened = window.open(url, "_blank", "noopener"); } catch (e) { opened = null; }
    return !!opened;
  }

  function showPasteDialog(title, sub, url) {
    $("share-title").textContent = title;
    $("share-sub").textContent = sub;
    $("share-url").value = url;
    if (!$("share-dialog").open) $("share-dialog").showModal();
    setTimeout(function () { $("share-url").select(); }, 30);
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch (e) {
      // Older webviews and non-secure origins lack the async clipboard API.
      try {
        var field = $("share-url");
        field.value = text;
        field.focus();
        field.select();
        return document.execCommand("copy");
      } catch (e2) { return false; }
    }
  }

  async function uploadPaste(text, title) {
    return await api("/share", { content: text, title: title }, 120000);
  }

  async function uploadVisible(button, text, title) {
    if (!text) { toast("There is nothing to upload.", true); return; }
    button.disabled = true;
    toast("Uploading to pastefy.app…");
    try {
      var paste = await uploadPaste(text, title);
      showPasteDialog(
        "Paste uploaded",
        "Anyone with this link can read the text. Unlisted pastes are not shown in public listings.",
        paste.url
      );
      toast("Uploaded to pastefy.app.");
    } catch (e) {
      toast(e.message, true);
    } finally {
      button.disabled = false;
    }
  }

  function reportTypeFor(report) {
    if (report && (report.status === "error" || report.status === "rejected")) return "error";
    return "wrong";
  }

  function reportDialectFor(report) {
    var value = String((report && (report.language || report.output_dialect)) || "").toLowerCase();
    return value === "luau" ? "Luau" : "Unknown";
  }

  function defaultReportTitle(report) {
    var name = (els.filename.value || "sample.lua").trim() || "sample.lua";
    return "[Obfuscation] " + name + (report ? " — " + (report.status || "unknown") : " — reconstruction report");
  }

  function reportInputText(report) {
    // The exact bytes behind the displayed report, not the current editor text,
    // which may have been edited after the run.
    return report ? (state.reportInput || "") : (els.source.value || "");
  }

  function buildReportDetails(report, input, output, notes) {
    var lines = [];
    var version = state.health ? state.health.version : "unknown";
    var aiBuild = !!(state.health && state.health.features && state.health.features.renamer);
    lines.push("BAKA " + version + " (" + (aiBuild ? "AI build" : "standard build") + ")");
    if (report) {
      lines.push("Status: " + (report.status || "unknown") + (report.ok ? "" : " (not verified)"));
      lines.push("Language: " + (report.language || "unknown") + " → output " + (report.output_dialect || "unknown"));
      lines.push("Input: " + report.input_bytes + " bytes, " + report.input_lines + " lines");
      lines.push("Output: " + report.output_bytes + " bytes, " + report.output_lines + " lines");
      if (report.timings) lines.push("Time: " + Math.round(report.timings.total_ms || 0) + " ms");
      if (report.transform) lines.push("Changes: " + report.transform.total_changes);
      lines.push("Verification: " + (report.verification && report.verification.status ? report.verification.status : "not run"));
      var diagnostics = (report.diagnostics && report.diagnostics.items) || [];
      if (diagnostics.length) {
        lines.push("Diagnostics:");
        diagnostics.slice(0, 10).forEach(function (d) {
          lines.push("- " + (d.code || "diagnostic") + " (" + (d.severity || "info") + "): " + (d.message || ""));
        });
        if (diagnostics.length > 10) lines.push("- … and " + (diagnostics.length - 10) + " more");
      }
      var engineNotes = report.notes || [];
      if (engineNotes.length) {
        lines.push("Engine notes:");
        engineNotes.slice(0, 6).forEach(function (note) { lines.push("- " + note); });
        if (engineNotes.length > 6) lines.push("- … and " + (engineNotes.length - 6) + " more");
      }
    } else {
      lines.push("Status: no reconstruction report");
      lines.push("Input: " + utf8Bytes(input) + " bytes, " + (input ? input.split("\n").length : 0) + " lines");
    }
    var userNotes = String(notes || "").trim();
    if (userNotes) {
      lines.push("");
      lines.push("Expected / actual:");
      lines.push(userNotes);
    }
    var text = lines.join("\n");
    // The form is prefilled through the URL; keep the query bounded.
    return text.length > 3500 ? text.slice(0, 3500) + "\n…" : text;
  }

  function buildIssueUrl(fields) {
    var query = [];
    ["title", "version", "obfuscator", "obfuscator_version", "dialect", "symptom", "details", "attachments"].forEach(function (key) {
      var value = fields[key];
      if (value == null || value === "") return;
      query.push(encodeURIComponent(key) + "=" + encodeURIComponent(value));
    });
    return "https://github.com/TheNinoDev/Baka/issues/new?template=obfuscation.yml" +
      (query.length ? "&" + query.join("&") : "");
  }

  function openReportDialog() {
    var report = state.report;
    var input = reportInputText(report);
    var output = report ? (report.code || "") : "";
    $("report-title").value = defaultReportTitle(report);
    $("report-obfuscator").value = loadPref("baka.report.obfuscator");
    $("report-obf-version").value = loadPref("baka.report.obfuscator-version");
    $("report-type").value = reportTypeFor(report);
    $("report-dialect").value = reportDialectFor(report);
    $("report-notes").value = "";
    $("report-attach-input").checked = !!input;
    $("report-attach-input").disabled = !input;
    $("report-input-note").textContent = input
      ? (fmtBytes(utf8Bytes(input)) + " · " + input.split("\n").length + " lines")
      : "No input available";
    $("report-attach-output").checked = !!output;
    $("report-attach-output").disabled = !output;
    $("report-output-note").textContent = output
      ? (fmtBytes(utf8Bytes(output)) + " · " + output.split("\n").length + " lines")
      : "No output yet";
    $("report-dialog").showModal();
    setTimeout(function () { $("report-title").focus(); }, 30);
  }

  async function createIssue(button) {
    var report = state.report;
    var input = reportInputText(report);
    var output = report ? (report.code || "") : "";
    var title = $("report-title").value.trim() || defaultReportTitle(report);
    if (title.length > 240) title = title.slice(0, 240);
    var obfuscator = $("report-obfuscator").value.trim();
    var obfuscatorVersion = $("report-obf-version").value.trim();
    savePref("baka.report.obfuscator", obfuscator);
    savePref("baka.report.obfuscator-version", obfuscatorVersion);
    var attachments = [];
    button.disabled = true;
    button.classList.add("busy");
    $("report-cancel").disabled = true;
    toast("Preparing the issue form…");
    try {
      if ($("report-attach-input").checked && input) {
        var inputPaste = await uploadPaste(input, "BAKA input — " + (els.filename.value || "script"));
        attachments.push("- Input: " + inputPaste.raw_url);
      }
      if ($("report-attach-output").checked && output) {
        var outputPaste = await uploadPaste(output, "BAKA output — " + baseFilename());
        attachments.push("- Output: " + outputPaste.raw_url);
      }
      var details = buildReportDetails(report, input, output, $("report-notes").value);
      var url = buildIssueUrl({
        title: title,
        version: state.health ? state.health.version : "unknown",
        obfuscator: obfuscator,
        obfuscator_version: obfuscatorVersion,
        dialect: $("report-dialect").value,
        symptom: $("report-type").value === "error"
          ? "Deobfuscation reports a failure or a fallback"
          : "The output is readable but behaves differently",
        details: details,
        attachments: attachments.length
          ? "Unlisted paste links:\n" + attachments.join("\n")
          : "No files were attached by the workspace; describe the sample in Details."
      });
      $("report-dialog").close();
      var opened = await openExternal(url);
      if (opened) {
        toast("The prefilled GitHub issue is open in your browser.");
      } else {
        showPasteDialog(
          "Open the issue form",
          "The browser did not open. Copy this link into your browser, review the prefilled form and submit it.",
          url
        );
      }
    } catch (e) {
      toast(e.message, true);
    } finally {
      button.disabled = false;
      button.classList.remove("busy");
      $("report-cancel").disabled = false;
    }
  }

  async function runManualVerify() {
    if (!state.report || !state.report.code) { toast("Reconstruct a script first.", true); return; }
    var target = state.report;
    var original = state.reportInput || "";
    if (!original) { toast("The input this output was built from is no longer available.", true); return; }
    var button = $("btn-verify");
    var seq = ++state.runSeq;
    button.disabled = true;
    var label = button.innerHTML;
    button.textContent = "Verifying…";
    try {
      var options = collectOptions();
      // A manual verification is an explicit request for the strongest check
      // available, so it always runs both the structural and the differential
      // comparison regardless of the reconstruction toggles.
      options.verify = true;
      options.differential = true;
      var v = await api("/verify", {
        original: original,
        generated: target.code,
        options: options
      }, 600000);
      if (seq !== state.runSeq || state.report !== target) return;
      state.verification = v;
      renderVerification(v, target);
      showTab("verify");
      toast("Verification " + v.status + ".");
    } catch (e) {
      if (seq === state.runSeq) toast(e.message, true);
    } finally {
      button.disabled = state.running || !state.report;
      button.innerHTML = label;
    }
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
    var ext = state.report && state.report.output_dialect === "luau" ? ".luau" : ".lua";
    downloadFile(baseFilename() + ".recovered" + ext, code);
  });

  $("btn-json").addEventListener("click", function () {
    var payload = null;
    var suffix = "report";
    if (state.lastKind === "analyze" && state.analysisOutcome) {
      payload = state.analysisOutcome;
      suffix = "analysis";
    } else if (state.report) {
      payload = state.report;
      suffix = "report";
    }
    if (!payload) { toast("Nothing to export yet.", true); return; }
    downloadFile(baseFilename() + "." + suffix + ".json", JSON.stringify(payload, null, 2), "application/json");
  });

  $("btn-verify").addEventListener("click", runManualVerify);

  $("btn-share-input").addEventListener("click", function () {
    uploadVisible(this, els.source.value || "", "BAKA input — " + (els.filename.value || "script"));
  });

  $("btn-share-output").addEventListener("click", function () {
    var code = state.report ? state.report.code : "";
    if (!code) { toast("Nothing to upload yet.", true); return; }
    uploadVisible(this, code, "BAKA output — " + baseFilename());
  });

  $("btn-report").addEventListener("click", openReportDialog);

  $("share-copy").addEventListener("click", async function () {
    var url = $("share-url").value;
    if (!url) return;
    var copied = await copyText(url);
    toast(copied ? "Link copied." : "Could not copy the link.", !copied);
  });

  $("share-open").addEventListener("click", async function () {
    var url = $("share-url").value;
    if (!url) return;
    var opened = await openExternal(url);
    if (!opened) toast("The browser did not open; copy the link instead.", true);
  });

  $("share-done").addEventListener("click", function () { $("share-dialog").close(); });
  $("report-cancel").addEventListener("click", function () { $("report-dialog").close(); });
  $("report-create").addEventListener("click", function () { createIssue(this); });
  $("report-dialog").addEventListener("cancel", function (ev) {
    // Escape must not hide the dialog while the uploads are still running.
    if ($("report-create").disabled) ev.preventDefault();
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

  // A fetch that is still in flight must never write into the editor after the
  // dialog was cancelled or closed, so every open increments the sequence.
  var fetchSeq = 0;

  $("url-confirm").addEventListener("click", async function (ev) {
    ev.preventDefault();
    var button = $("url-confirm");
    if (button.disabled) return;
    var raw = $("url-input").value.trim();
    if (!raw) { $("url-input").focus(); return; }
    var url = extractUrl(raw);
    $("url-input").value = url;
    var dialog = $("url-dialog");
    var label = button.textContent;
    var seq = ++fetchSeq;
    button.disabled = true;
    button.textContent = "Fetching…";
    try {
      var doc = await api("/fetch", { url: url }, 120000);
      if (seq !== fetchSeq) return;
      els.source.value = doc.source;
      try {
        var path = new URL(doc.final_url).pathname.split("/").filter(Boolean).pop();
        if (path) els.filename.value = path;
      } catch (e) { /* keep the current name */ }
      refreshSourceMeta();
      saveState();
      dialog.close();
      var meta = (doc.status || 200) + " · " + (doc.content_type || "unknown type") + " · " + fmtBytes(doc.bytes)
        + " · sha256 " + String(doc.sha256 || "").slice(0, 16) + (doc.redirects && doc.redirects.length ? " · " + doc.redirects.length + " redirect(s)" : "");
      toast("Fetched " + meta);
    } catch (e) {
      if (seq === fetchSeq) toast(e.message, true);
    } finally {
      button.disabled = false;
      button.textContent = label;
    }
  });

  $("url-cancel").addEventListener("click", function () {
    fetchSeq += 1;
    $("url-dialog").close();
  });
  $("url-dialog").addEventListener("close", function () {
    fetchSeq += 1;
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

  ["opt-mode", "opt-dialect", "opt-verify", "opt-differential", "opt-analysis", "opt-evaluate", "opt-region", "opt-inline", "opt-handlers", "opt-unroll", "opt-whole", "opt-blank", "opt-types", "opt-dynamic", "opt-depth", "opt-place-id", "opt-game-id", "opt-fallback", "opt-indent", "opt-rounds", "opt-profiles", "opt-steps", "opt-verify-ms"].forEach(function (id) {
    $(id).addEventListener("change", function () {
      syncVerifyOptions();
      updateModeHint();
      saveState();
    });
  });
  // The range control updates its label while the thumb is still moving.
  $("opt-steps").addEventListener("input", updateStepSlider);

  function syncVerifyOptions() {
    $("opt-differential").disabled = !$("opt-verify").checked;
  }
  ["trace-level", "trace-cap"].forEach(function (id) {
    $(id).addEventListener("change", saveState);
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

  initSelects();
  initSplitter();
  restoreState();
  updateStepSlider();
  applyAiSettings();
  syncVerifyOptions();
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
    $("btn-open").addEventListener("click", openFileDialog);
    $("btn-hint-open").addEventListener("click", openFileDialog);
    els.fileInput.addEventListener("change", function () {
      var file = els.fileInput.files && els.fileInput.files[0];
      if (file) loadDroppedFile(file);
    });
    $("btn-hint-url").addEventListener("click", function () { $("btn-fetch").click(); });
    window.addEventListener("keydown", function (ev) {
      if ((ev.ctrlKey || ev.metaKey) && (ev.key === "o" || ev.key === "O")) {
        ev.preventDefault();
        openFileDialog();
      }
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
    var aiBuild = !!(health.features && health.features.renamer);
    var mobile = !!(health.features && health.features.mobile);
    state.mobile = mobile;
    $("about-channel").textContent = aiBuild
      ? "AI build"
      : (/-dev$/.test(health.version) ? "Developer build" : "Standard build");
    $("tab-rename").hidden = !aiBuild;
    $("settings-ai-tab").hidden = !aiBuild;
    if (!aiBuild && state.settingsTab === "ai") showSettingsTab("general");
    if (aiBuild) {
      $("rename-sub").textContent = "This step runs only when you open this tab. Reconstruction never waits for it.";
    }
    if (mobile) {
      // The Android shell owns the system chrome and installs updates as a
      // package, so the in-app updater must never run there.
      document.body.classList.add("mobile");
      $("about-update").textContent = "Android builds are updated by installing a newer APK.";
      $("about-check").hidden = true;
    }
    initWindowChrome(health);
    if (!mobile) {
      // Check in the background at startup; About shows the result and a dot
      // appears on the settings button when an update exists.
      checkUpdate(false, true);
    }
  }).catch(function () {
    $("engine-version").textContent = "offline";
    finishStatus("Engine unreachable", "warn");
  });
})();
