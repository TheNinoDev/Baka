//! Embedded workspace assets.
//!
//! The desktop and headless modes serve exactly the same files, which are
//! compiled into the binary so BAKA stays a single portable executable with no
//! runtime asset directory.

pub struct Asset {
    pub path: &'static str,
    pub mime: &'static str,
    pub body: &'static str,
}

pub const INDEX: Asset = Asset {
    path: "index.html",
    mime: "text/html; charset=utf-8",
    body: include_str!("../assets/index.html"),
};

pub const CSS: Asset = Asset {
    path: "app.css",
    mime: "text/css; charset=utf-8",
    body: include_str!("../assets/app.css"),
};

pub const JS: Asset = Asset {
    path: "app.js",
    mime: "text/javascript; charset=utf-8",
    body: include_str!("../assets/app.js"),
};

pub const FAVICON: Asset = Asset {
    path: "favicon.svg",
    mime: "image/svg+xml",
    body: include_str!("../assets/favicon.svg"),
};

/// Look up an embedded asset by request path.
pub fn find(path: &str) -> Option<&'static Asset> {
    let path = path.trim_start_matches('/');
    match path {
        "" | "index.html" => Some(&INDEX),
        "app.css" => Some(&CSS),
        "app.js" => Some(&JS),
        "favicon.svg" | "favicon.ico" => Some(&FAVICON),
        _ => None,
    }
}

pub fn all() -> [&'static Asset; 4] {
    [&INDEX, &CSS, &JS, &FAVICON]
}
