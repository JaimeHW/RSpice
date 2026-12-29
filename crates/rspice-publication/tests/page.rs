//! What an author writes stays text in the HTML of a page.

use rspice_publication::{
    Packer, Page,
    format::*,
    page::{Front, Message, Version, assets, hash, index, message},
};

const NASTY: &str = "\"><script>alert(1)</script>&amp; '</title>";

fn page() -> Page {
    let mut packer = Packer::new();
    let card = packer.add(FileKind::Png, b"not really a picture").unwrap();
    let text = packer.add(FileKind::Text, b"* one\n").unwrap();
    packer
        .finish(Page {
            format: FORMAT,
            title: NASTY.into(),
            author: NASTY.into(),
            summary: NASTY.into(),
            licence: Licence::CcBy4,
            app_version: "0.1.0".into(),
            based_on: None,
            sheets: vec![],
            results: vec![ResultSet {
                name: NASTY.into(),
                about: NASTY.into(),
                note: vec![NASTY.into()],
                note_figure: 0,
                stale: false,
                figures: vec![Figure {
                    name: NASTY.into(),
                    picture: vec![],
                    lists: vec![],
                    on_circuit: OnCircuit::default(),
                    content: Content::Circuit {},
                }],
                values: vec![Measured {
                    name: NASTY.into(),
                    value: NASTY.into(),
                    limit: NASTY.into(),
                    verdict: Verdict::Fail,
                    why: String::new(),
                    figure: 0,
                }],
            }],
            notes: vec![NASTY.into()],
            texts: vec![TextFile {
                name: NASTY.into(),
                language: Language::Spice,
                about: String::new(),
                file: Some(text),
            }],
            project: None,
            opens: Opens::default(),
            card: Some(card),
            store: vec![],
            parts: vec![],
        })
        .unwrap()
        .page
}

fn versions() -> Vec<Version> {
    [(1, 1_766_016_000), (2, 1_782_691_199), (3, 1_798_761_600)]
        .map(|(number, published)| Version {
            number,
            published,
            changes: NASTY.into(),
            removed: number == 2,
        })
        .into()
}

fn front<'a>(page: &'a Page, versions: &'a [Version]) -> Front<'a> {
    Front {
        page,
        slug: "k7q2m9xdabcd",
        version: 3,
        versions,
        listed: false,
        embed: false,
        origin: "https://pages.test",
    }
}

#[test]
fn what_an_author_wrote_cannot_become_markup() {
    let page = page();
    let html = index(&front(&page, &versions()));
    assert!(!html.contains("<script>"), "{html}");
    assert!(!html.contains("alert(1)</script>"), "{html}");
    // Two scripts: the program, and the facts it reads.
    assert_eq!(html.matches("<script").count(), 2);
    assert_eq!(html.matches("</script").count(), 2);
    assert_eq!(html.matches("</title>").count(), 1);
    // The facts come through unchanged.
    let facts = html.split("id=\"facts\">").nth(1).unwrap();
    let facts = facts.split("</script>").next().unwrap();
    let facts: serde_json::Value = serde_json::from_str(facts).unwrap();
    assert_eq!(facts["versions"][0]["number"], 3);
    assert_eq!(facts["versions"][0]["changes"], NASTY);
    // What was written about a removed version is gone with it.
    assert_eq!(facts["versions"][1]["changes"], "");
}

#[test]
fn links_and_search_engines_are_told_the_right_address() {
    let page = page();
    let versions = versions();
    let mut front = front(&page, &versions);
    let html = index(&front);
    assert!(html.contains("<link rel=\"canonical\" href=\"https://pages.test/k7q2m9xdabcd\">"));
    assert!(html.contains("content=\"https://pages.test/k7q2m9xdabcd/v3/f/0\""));
    assert!(html.contains("content=\"noindex\""));
    assert!(html.contains("<time datetime=\"2027-01-01\">1 January 2027</time>"));
    front.listed = true;
    front.version = 2;
    let html = index(&front);
    assert!(!html.contains("noindex"));
    assert!(html.contains("28 June 2026"));
    front.embed = true;
    assert!(index(&front).contains("content=\"noindex\""));
}

#[test]
fn a_page_names_only_files_that_exist() {
    let names: Vec<_> = assets().map(|asset| asset.address()).collect();
    let page = page();
    let html = index(&front(&page, &versions())) + &message(Message::NotFound);
    let marker = format!("/_page/{}/", hash());
    for piece in html.split("/_page/").skip(1) {
        let address = format!("/_page/{}", piece.split('"').next().unwrap());
        assert!(
            address.starts_with(&marker) && names.contains(&address),
            "{address}"
        );
    }
    assert!(names.len() > 5);
    // The address of a page has no slash at its end, so a relative one would
    // lead to another page.
    for mark in ["href=\"", "src=\""] {
        for piece in html.split(mark).skip(1) {
            let address = piece.split('"').next().unwrap();
            assert!(
                address.starts_with('/') || address.starts_with("https://"),
                "{address}"
            );
        }
    }
}

#[test]
fn every_file_of_the_program_is_served() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("page");
    let mut written: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    written.sort();
    let mut served: Vec<_> = assets()
        .map(|asset| asset.name)
        .filter(|name| name.ends_with(".js") || name.ends_with(".css"))
        .collect();
    served.sort();
    assert_eq!(served, written);
}
