//! The web page of a published circuit.
//!
//! The server and RSpice's Preview send the same page: the HTML of [`index`],
//! and the files of the page's program from [`assets`]. The program is plain
//! JavaScript in the crate's `page` folder. It reads the description at
//! `/<slug>/v<N>/page.json` and loads the page's files from
//! `/<slug>/v<N>/f/<index>` as a visitor asks for them.
//!
//! A page is at `/<slug>`, its newest version, and at `/<slug>/v<N>`. Neither
//! ends with a slash, so every address in it starts with one.

use std::{fmt::Write, sync::OnceLock};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    format::{Licence, Page, Verdict},
    pack::hex,
};

/// The policy for a page that a browser opens as a page of its own.
///
/// It is the last line of defence, not the first: the page's program never
/// turns text into markup, and nothing on the page loads from another site.
pub const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     font-src 'self'; img-src 'self' blob:; connect-src 'self'; base-uri 'none'; \
     form-action 'none'; frame-ancestors 'none'; \
     require-trusted-types-for 'script'; trusted-types 'none'";

/// The policy for a page inside a frame on another site.
pub const EMBED_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     font-src 'self'; img-src 'self' blob:; connect-src 'self'; base-uri 'none'; \
     form-action 'none'; frame-ancestors *; \
     require-trusted-types-for 'script'; trusted-types 'none'";

const HOME: &str = "https://rspice.app/";

/// A search engine reads the beginning of a long page, and a visitor waits for
/// all of it, so the readable text ends after this many bytes.
const READABLE_BYTES: usize = 48 * 1024;

/// One file of the page's program.
#[derive(Clone, Copy, Debug)]
pub struct Asset {
    pub name: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
}

impl Asset {
    /// Where the page asks for it. The address changes with the program, so a
    /// browser may keep the file for good.
    pub fn address(&self) -> String {
        format!("/_page/{}/{}", hash(), self.name)
    }
}

macro_rules! program {
    ($($name:literal)*) => {
        &[$(Asset {
            name: $name,
            content_type: content_type($name),
            bytes: include_bytes!(concat!("../page/", $name)),
        }),*]
    };
}
macro_rules! fonts {
    ($($name:literal)*) => {
        &[$(Asset {
            name: $name,
            content_type: "font/woff2",
            bytes: include_bytes!(concat!("../../../assets/fonts/", $name)),
        }),*]
    };
}

const PROGRAM: &[Asset] = program![
    "address.js"
    "axes.js"
    "bar.js"
    "circuit.js"
    "data.js"
    "design.js"
    "dom.js"
    "downloads.js"
    "drawing.js"
    "figure.js"
    "focus.js"
    "format.js"
    "grids.js"
    "hands.js"
    "info.js"
    "ink.js"
    "lanes.js"
    "list.js"
    "main.js"
    "plane.js"
    "raster.js"
    "readings.js"
    "report.js"
    "roots.js"
    "rows.js"
    "scroll.js"
    "series.js"
    "shapes.js"
    "sheet.js"
    "spans.js"
    "store.js"
    "strip.js"
    "strips.js"
    "syntax.js"
    "table.js"
    "text.js"
    "thumb.js"
    "view.js"
    "zip.js"
    "page.css"
];
const FONTS: &[Asset] = fonts![
    "RSpiceWebSans-Regular.woff2"
    "RSpiceWebSans-Medium.woff2"
    "RSpiceWebSans-SemiBold.woff2"
    "RSpiceWebMono-Regular.woff2"
    "RSpiceWebMono-Medium.woff2"
    "RSpiceWebSymbols-Regular.woff2"
];
const LOGO: Asset = Asset {
    name: "logo.svg",
    content_type: "image/svg+xml",
    bytes: include_bytes!("../../../assets/brand/logo.svg"),
};

const fn content_type(name: &str) -> &'static str {
    match name.as_bytes() {
        [.., b'.', b'c', b's', b's'] => "text/css; charset=utf-8",
        _ => "text/javascript; charset=utf-8",
    }
}

/// Every file of the page's program.
pub fn assets() -> impl Iterator<Item = Asset> {
    PROGRAM.iter().chain(FONTS).chain([&LOGO]).copied()
}

/// The part of the program's address that changes with it. The files name each
/// other, so they share one.
pub fn hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        let mut digest = Sha256::new();
        for asset in assets() {
            digest.update(asset.name);
            digest.update((asset.bytes.len() as u64).to_le_bytes());
            digest.update(asset.bytes);
        }
        hex(&digest.finalize()[..8])
    })
}

/// What the server knows about a page, beside its description.
#[derive(Clone, Copy, Debug)]
pub struct Front<'a> {
    pub page: &'a Page,
    /// The first part of the page's address.
    pub slug: &'a str,
    /// The version that is shown.
    pub version: u32,
    /// Every version, in any order. The highest number that is not removed is
    /// the newest.
    pub versions: &'a [Version],
    /// The author lets search engines list the page.
    pub listed: bool,
    /// For a frame on another site.
    pub embed: bool,
    /// Scheme and host, without a slash at the end.
    pub origin: &'a str,
}

/// One version of a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Version {
    pub number: u32,
    /// Seconds since 1970, UTC.
    pub published: i64,
    /// What the author wrote about the change. Empty for the first version.
    pub changes: String,
    /// Its author removed it, so it no longer opens.
    pub removed: bool,
}

/// What the program needs before it reads the description.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Facts<'a> {
    slug: &'a str,
    version: u32,
    versions: Vec<Version>,
    embed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<Preview<'a>>,
}

/// What is different while only the author sees the page.
#[derive(Clone, Copy, Serialize)]
struct Preview<'a> {
    /// The beginning of every address of the page and of its program.
    root: &'a str,
    /// Where the pages of other people are.
    origin: &'a str,
}

/// The HTML of a page.
///
/// It holds the title, the author and the text of the page, so a link card, a
/// search engine and a browser without JavaScript can read them.
pub fn index(front: &Front) -> String {
    html(front, None)
}

/// The HTML of a page before it is published. It asks for everything, its
/// program too, at an address that begins with `root`, such as `/3f9c…`.
/// Nobody else can open those, so the page offers no link to itself.
pub fn preview(front: &Front, root: &str) -> String {
    let origin = front.origin;
    html(front, Some(Preview { root, origin }))
}

fn html(front: &Front, preview: Option<Preview>) -> String {
    let page = front.page;
    let root = preview.map_or("", |preview| preview.root);
    let base = format!("{root}/{}/v{}", front.slug, front.version);
    let title = escape(&page.title);
    let author = escape(&page.author);
    let summary = match page.summary.trim() {
        "" => format!("A circuit by {author}, published from RSpice."),
        summary => escape(summary),
    };
    let mut versions = front.versions.to_vec();
    versions.sort_by_key(|version| std::cmp::Reverse(version.number));
    for version in versions.iter_mut().filter(|version| version.removed) {
        // What the author wrote about it is gone with it.
        version.changes.clear();
    }
    let published = versions
        .iter()
        .find(|version| version.number == front.version)
        .map(|version| Date::new(version.published));

    let mut head = String::new();
    let mut meta = |kind: &str, name: &str, content: &str| {
        let _ = writeln!(head, "<meta {kind}=\"{name}\" content=\"{content}\">");
    };
    meta("name", "description", &summary);
    meta("name", "author", &author);
    if !front.listed || front.embed {
        meta("name", "robots", "noindex");
    }
    meta("property", "og:type", "article");
    meta("property", "og:site_name", &format!("{author} on RSpice"));
    meta("property", "og:title", &title);
    meta("property", "og:description", &summary);
    meta(
        "property",
        "og:url",
        &format!("{}/{}", front.origin, front.slug),
    );
    if let Some(date) = &published {
        meta("property", "article:published_time", &date.iso());
    }
    if let Some(card) = page.card {
        let picture = format!("{}{base}/f/{card}", front.origin);
        meta("property", "og:image", &picture);
        meta("property", "og:image:width", "1200");
        meta("property", "og:image:height", "630");
        meta("property", "og:image:alt", &format!("Schematic of {title}"));
        meta("name", "twitter:card", "summary_large_image");
    } else {
        meta("name", "twitter:card", "summary");
    }
    let _ = write!(
        head,
        "<link rel=\"canonical\" href=\"{}/{}\">\n\
         <link rel=\"preload\" href=\"{base}/page.json\" as=\"fetch\" crossorigin>\n",
        front.origin, front.slug,
    );
    for name in [
        "RSpiceWebSans-Regular.woff2",
        "RSpiceWebSans-SemiBold.woff2",
    ] {
        let _ = writeln!(
            head,
            "<link rel=\"preload\" href=\"{root}/_page/{}/{name}\" as=\"font\" type=\"font/woff2\" crossorigin>",
            hash(),
        );
    }
    for asset in PROGRAM.iter().filter(|asset| asset.name.ends_with(".js")) {
        let _ = writeln!(
            head,
            "<link rel=\"modulepreload\" href=\"{root}{}\">",
            asset.address()
        );
    }
    let _ = write!(
        head,
        "<script type=\"module\" src=\"{root}/_page/{}/main.js\"></script>",
        hash()
    );

    let facts = serde_json::to_string(&Facts {
        slug: front.slug,
        version: front.version,
        versions,
        embed: front.embed,
        preview,
    })
    .expect("facts are plain data")
    // The text of a script ends at the first "</script", also inside a string.
    .replace('<', "\\u003c");

    let mut by = format!("<b><bdi>{author}</bdi></b>");
    if let Some(date) = &published {
        let _ = write!(
            by,
            "<s></s><time datetime=\"{}\">{}</time>",
            date.iso(),
            date.words()
        );
    }
    let bar = format!(
        "<header class=\"top\">{}<div class=\"who\"><h1 dir=\"auto\" title=\"{title}\">{title}</h1>\
         <p class=\"by\">{by}</p></div></header>",
        brand(root),
    );
    let class = if front.embed { "app embed" } else { "app" };
    document(
        root,
        &format!("{title}, by {author}"),
        &head,
        &format!(
            "<div class=\"{class}\">{bar}\n<main class=\"view\"><article class=\"plain\">{}</article></main></div>\n\
             <script type=\"application/json\" id=\"facts\">{facts}</script>",
            readable(page, &base),
        ),
    )
}

/// A page that takes the place of a published page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    RemovedByAuthor,
    RemovedByRspice,
    /// The author removed this version, and the page has others.
    VersionRemoved {
        slug: &'a str,
        version: u32,
    },
    /// Nothing was ever published here.
    NotFound,
}

/// The HTML of a [`Message`].
pub fn message(message: Message) -> String {
    let (heading, text) = match message {
        Message::RemovedByAuthor => (
            "The author removed this page".to_owned(),
            "The link no longer opens anything.".to_owned(),
        ),
        Message::RemovedByRspice => (
            "RSpice removed this page".to_owned(),
            "It broke the rules for published pages. The author has been told why.".to_owned(),
        ),
        Message::VersionRemoved { slug, version } => (
            format!("The author removed version {version} of this page"),
            format!("<a href=\"/{}\">Open the newest version</a>", escape(slug)),
        ),
        Message::NotFound => (
            "There is no page at this address".to_owned(),
            "Check the link, or ask the person who sent it.".to_owned(),
        ),
    };
    document(
        "",
        &heading,
        "<meta name=\"robots\" content=\"noindex\">",
        &format!(
            "<header class=\"top solo\">{}</header>\n\
             <main class=\"gone\"><h1>{heading}</h1><p>{text}</p></main>",
            brand(""),
        ),
    )
}

fn document(root: &str, title: &str, head: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>{title}</title>\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"color-scheme\" content=\"dark\">\n\
         <meta name=\"theme-color\" content=\"#1a2024\">\n\
         <link rel=\"icon\" href=\"{root}{}\" type=\"image/svg+xml\">\n\
         <link rel=\"stylesheet\" href=\"{root}/_page/{}/page.css\">\n\
         {head}\n</head>\n<body>\n{body}\n</body>\n</html>\n",
        LOGO.address(),
        hash(),
    )
}

/// The way to RSpice's own site. It leaves a frame that the page is in.
fn brand(root: &str) -> String {
    format!(
        "<a class=\"brand\" href=\"{HOME}\" target=\"_top\"><img src=\"{root}{}\" alt=\"\" width=\"26\" height=\"26\">RSpice</a>",
        LOGO.address()
    )
}

/// The text of the page, for a search engine and for a browser without
/// JavaScript.
fn readable(page: &Page, base: &str) -> String {
    let mut out = String::new();
    let mut add = |html: String| {
        if out.len() < READABLE_BYTES {
            out.push_str(&html);
        }
    };
    let paragraph = |text: &str| format!("<p dir=\"auto\">{}</p>", escape(text));
    if !page.summary.is_empty() {
        add(paragraph(&page.summary));
    }
    page.notes.iter().for_each(|text| add(paragraph(text)));
    if !page.sheets.is_empty() {
        add("<h2>Schematic</h2>".into());
        for sheet in &page.sheets {
            add(paragraph(&sheet.name));
        }
    }
    for set in &page.results {
        add(format!("<h2 dir=\"auto\">{}</h2>", escape(&set.name)));
        for text in [&set.about].into_iter().chain(&set.note) {
            if !text.is_empty() {
                add(paragraph(text));
            }
        }
        for value in &set.values {
            let shown = if value.value.is_empty() {
                "not measured"
            } else {
                &value.value
            };
            let mut line = format!("{}: {shown}", value.name);
            if !value.limit.is_empty() {
                let _ = write!(line, " ({})", value.limit);
            }
            if value.verdict == Verdict::Fail {
                line.push_str(", outside the limit");
            }
            add(paragraph(&line));
        }
    }
    let files = page
        .texts
        .iter()
        .map(|text| (text.name.as_str(), text.file))
        .chain(page.project.map(|file| ("RSpice project", Some(file))));
    let mut heading = Some("<h2>Files</h2>");
    for (name, file) in files {
        add(heading.take().unwrap_or_default().into());
        let name = escape(name);
        add(match file {
            Some(file) => {
                format!("<p><a href=\"{base}/f/{file}\" dir=\"auto\">{name}</a></p>")
            }
            None => format!("<p dir=\"auto\">{name}, not included</p>"),
        });
    }
    add(format!("<p>{}</p>", page.licence.name()));
    add("<p>The schematic and the graphs need JavaScript.</p>".into());
    out
}

impl Licence {
    /// The name that people know it by.
    pub fn name(self) -> &'static str {
        match self {
            Self::AllRightsReserved => "All rights reserved",
            Self::CcBy4 => "CC BY 4.0",
            Self::CcBySa4 => "CC BY-SA 4.0",
            Self::Cc0 => "CC0 1.0",
            Self::CernOhlP2 => "CERN-OHL-P-2.0",
            Self::CernOhlS2 => "CERN-OHL-S-2.0",
            Self::Mit => "MIT",
        }
    }
}

/// A day of the calendar, in UTC.
struct Date {
    year: i64,
    month: u32,
    day: u32,
}

impl Date {
    /// Counts in eras of 400 years that begin on 1 March, so the leap day is
    /// the last day of a year.
    fn new(seconds: i64) -> Self {
        let days = seconds.div_euclid(86_400) + 719_468;
        let era = days.div_euclid(146_097);
        let day = days.rem_euclid(146_097);
        let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
        let day = day - (365 * year + year / 4 - year / 100);
        let month = (5 * day + 2) / 153;
        let march = month < 10;
        Self {
            year: era * 400 + year + i64::from(!march),
            month: (if march { month + 3 } else { month - 9 }) as u32,
            day: (day - (153 * month + 2) / 5 + 1) as u32,
        }
    }

    fn iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    fn words(&self) -> String {
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let month = MONTHS[self.month as usize - 1];
        format!("{} {month} {}", self.day, self.year)
    }
}

/// Text as HTML, also inside a quoted attribute.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(letter),
        }
    }
    out
}
