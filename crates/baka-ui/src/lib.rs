//! Embedded workspace assets.
//!
//! The desktop and headless modes serve exactly the same files, which are
//! compiled into the binary so BAKA stays a single portable executable with no
//! runtime asset directory.

pub struct Asset {
    pub path: &'static str,
    pub mime: &'static str,
    pub body: &'static [u8],
}

impl Asset {
    /// The asset text, for the HTML, CSS and JavaScript sources. The font and
    /// the logo are bytes only and never call this.
    pub fn text(&self) -> &'static str {
        std::str::from_utf8(self.body).expect("embedded text asset must be UTF-8")
    }
}

pub const INDEX: Asset = Asset {
    path: "index.html",
    mime: "text/html; charset=utf-8",
    body: include_bytes!("../assets/index.html"),
};

pub const CSS: Asset = Asset {
    path: "app.css",
    mime: "text/css; charset=utf-8",
    body: include_bytes!("../assets/app.css"),
};

pub const JS: Asset = Asset {
    path: "app.js",
    mime: "text/javascript; charset=utf-8",
    body: include_bytes!("../assets/app.js"),
};

/// The brand mark, extracted from the `COLR` glyph U+E000 of Baka Sans.
pub const LOGO: Asset = Asset {
    path: "logo.svg",
    mime: "image/svg+xml",
    body: include_bytes!("../assets/logo.svg"),
};

/// Baka Sans Regular, the brand typeface. The workspace uses it for the
/// wordmark; the same file carries the colour logo glyph the SVG was taken
/// from.
pub const FONT: Asset = Asset {
    path: "baka-sans.ttf",
    mime: "font/ttf",
    body: include_bytes!("../assets/baka-sans.ttf"),
};

/// Look up an embedded asset by request path.
pub fn find(path: &str) -> Option<&'static Asset> {
    let path = path.trim_start_matches('/');
    match path {
        "" | "index.html" => Some(&INDEX),
        "app.css" => Some(&CSS),
        "app.js" => Some(&JS),
        "logo.svg" | "favicon.svg" | "favicon.ico" => Some(&LOGO),
        "baka-sans.ttf" => Some(&FONT),
        _ => None,
    }
}

pub fn all() -> [&'static Asset; 5] {
    [&INDEX, &CSS, &JS, &LOGO, &FONT]
}