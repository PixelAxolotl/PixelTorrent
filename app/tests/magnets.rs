//! Pasting several magnet links, and links copied in other programs.

use pixeltorrent::magnets::{review, split_links, ClipboardWatch, Verdict, MAX_LINKS};

fn link(n: usize, name: &str) -> String {
    format!("magnet:?xt=urn:btih:{n:040x}&dn={name}")
}

fn id(n: usize) -> String {
    format!("{n:040x}")
}

#[test]
fn every_line_is_judged_and_keeps_its_place() {
    let text = [
        link(1, "One"),
        "hello".into(),
        String::new(),
        link(2, "Two+words"),
        link(1, "One+again"),
        link(3, "Three"),
        "magnet:?xt=urn:btih:zz".into(),
    ]
    .join("\r\n");
    let found = review(&text, |known| known == id(3));
    let verdicts: Vec<&Verdict> = found.entries.iter().map(|e| &e.verdict).collect();
    assert_eq!(verdicts.len(), 6);
    assert_eq!(verdicts[0], &Verdict::Ready);
    assert!(matches!(verdicts[1], Verdict::Invalid(_)));
    assert_eq!(verdicts[2], &Verdict::Ready);
    assert_eq!(verdicts[3], &Verdict::Repeats(1));
    assert_eq!(verdicts[4], &Verdict::Listed);
    assert!(matches!(verdicts[5], Verdict::Invalid(_)));
    assert_eq!(found.entries[0].name, "One");
    assert_eq!(found.entries[1].name, "hello");
    assert_eq!(
        found.summary(),
        "2 can be added · 1 already in your list · 1 repeated · 2 not usable"
    );
}

#[test]
fn a_link_without_a_name_shows_its_hash() {
    let found = review(&format!("magnet:?xt=urn:btih:{}", id(7)), |_| false);
    assert_eq!(found.entries[0].name, id(7));
    assert!(found.entries[0].is_ready());
}

#[test]
fn links_on_one_line_are_told_apart() {
    let (a, b) = (link(1, "One"), link(2, "Two"));
    assert_eq!(split_links(&format!("{a} {b}")), [a.clone(), b.clone()]);
    assert_eq!(split_links(&format!("{a}{b}")), [a.clone(), b.clone()]);
    assert_eq!(split_links(&format!("\"{a}\", <{b}>")), [a.clone(), b]);
    assert_eq!(split_links(&format!("see {a}")), ["see".to_owned(), a]);
    assert!(split_links(" \n\t\n").is_empty());
}

#[test]
fn a_huge_paste_is_cut_and_says_so() {
    let text: Vec<String> = (1..=MAX_LINKS + 3).map(|n| link(n, "x")).collect();
    let found = review(&text.join("\n"), |_| false);
    assert_eq!(found.entries.len(), MAX_LINKS);
    assert_eq!(found.left_out, 3);
    assert!(found.summary().contains("3 left out"));
}

#[test]
fn a_copied_link_is_offered_once() {
    let mut watch = ClipboardWatch::default();
    // On the clipboard before the app looked.
    assert!(watch.look(&link(1, "Old")).is_empty());
    assert!(watch.look(&link(1, "Old")).is_empty());
    assert_eq!(watch.look(&link(2, "New")), [link(2, "New")]);
    assert!(watch.look(&link(2, "New")).is_empty());
    assert!(watch.look("something else").is_empty());
    assert!(watch.look(&link(2, "New")).is_empty(), "offered already");
}

#[test]
fn other_clipboard_text_is_ignored() {
    let mut watch = ClipboardWatch::default();
    watch.look("");
    assert!(watch.look("a password").is_empty());
    let page = format!("Read this:\n{}", link(1, "One"));
    assert!(watch.look(&page).is_empty());
    assert!(watch.look("magnet:?xt=broken").is_empty());
    let long = format!("{}{}", link(1, "One"), "x".repeat(300 * 1024));
    assert!(watch.look(&long).is_empty());
    let two = format!("{}\n\n{}\n", link(1, "One"), link(2, "Two"));
    assert_eq!(watch.look(&two).len(), 2);
}

#[test]
fn what_is_copied_while_paused_is_not_offered_later() {
    let mut watch = ClipboardWatch::default();
    watch.look("");
    watch.pause();
    assert!(watch.look(&link(1, "While+locked")).is_empty());
    assert_eq!(watch.look(&link(2, "After")).len(), 1);
}
