use pretty_assertions::assert_eq;
use sigmaos_pr::{paginate, PrOpts};

#[test]
fn paginates_with_header() {
    let lines: Vec<String> = (1..=60).map(|i| format!("line {i}")).collect();
    let o = PrOpts {
        page_length: 20,
        ..Default::default()
    };
    let out = paginate(&lines, &o);
    assert!(out.iter().any(|l| l.contains("Page 1")));
    assert!(out.iter().any(|l| l.contains("Page 2")));
}

#[test]
fn no_header_when_disabled() {
    let lines: Vec<String> = (1..=10).map(|i| i.to_string()).collect();
    let o = PrOpts {
        omit_header: true,
        header: false,
        ..Default::default()
    };
    let out = paginate(&lines, &o);
    assert!(!out.iter().any(|l| l.contains("Page")));
}

#[test]
fn page_range() {
    let lines: Vec<String> = (1..=100).map(|i| i.to_string()).collect();
    let o = PrOpts {
        page_length: 20,
        pages: Some((2, 2)),
        ..Default::default()
    };
    let out = paginate(&lines, &o);
    assert!(out.iter().any(|l| l.contains("Page 2")));
    assert!(!out.iter().any(|l| l.contains("Page 1")));
}
