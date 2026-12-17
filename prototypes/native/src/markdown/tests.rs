use super::*;

fn href(link: Link<'_>) -> Option<String> {
    match link {
        Link::Href(href) => Some(href.into()),
        Link::Wiki(_) => None,
    }
}

fn text(piece: &Piece) -> Option<&str> {
    if let Paint::Text { value, .. } = &piece.paint { Some(value) } else { None }
}

#[test]
fn inline_preserves_identifiers_and_recovers_at_the_next_opener() {
    for input in ["site_name file_path user_id", "Київ_тест_1", "2 * 3 * 4", "` `", "\\*literal\\*"] {
        let runs = inline(&href, input);
        assert!(runs.iter().all(|r| !r.code && !r.emphasis && !r.strong));
        assert_eq!(runs.iter().map(|r| r.text).collect::<String>(), input.replace('\\', ""));
    }
    for input in ["`bad and `ok`", "bad` and `ok`", "bad`, then `ok`", "a ` `ok`"] {
        let runs = inline(&href, input);
        assert_eq!(runs.iter().filter(|r| r.code).map(|r| r.text).collect::<Vec<_>>(), ["ok"], "{input}");
    }
    let runs = inline(&href, "**[Café](../a.md)** / _em_ / ``a`b`` / `one two`");
    assert!(runs[0].strong && runs[0].text == "Café");
    assert_eq!(runs[0].link.as_deref(), Some("../a.md"));
    assert!(runs.iter().any(|r| r.emphasis && r.text == "em"));
    assert_eq!(runs.iter().filter(|r| r.code).map(|r| r.text).collect::<Vec<_>>(), ["a`b", "one two"]);
}

#[test]
fn table_geometry_and_text_survive_wrapping_and_zoom() {
    assert!(table::header("a | b", "---|:foo").is_none());
    assert!(table::header("a | b", "---|---|---").is_none());
    assert!(table::header("a \\| b", "---|---").is_none());
    let src = "Name | Middle | Count\n:---|:---:|---:\nКиїв \\| A | **AB** | 1\n[River](river.md) | `a\\|b` | 209\nCafé | abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ | 8\n\nAfter";
    let doc = src.to_owned();
    let mut c = Canvas::new();
    for (width, scale) in [(680, 1.), (342, 1.25), (256, 1.75), (184, 2.)] {
        c.start(900, 900, scale);
        let layout = Layout::new(&c, &doc, width, &href);
        let items = &layout.pieces;
        let area = |s: &str| items.iter().find(|p| text(p) == Some(s)).unwrap_or_else(|| panic!("missing {s:?}")).area;
        assert_eq!(area("Name").x, area("Київ | A").x);
        let center = |a: Area| a.x * 2 + a.w;
        assert!(center(area("Middle")).abs_diff(center(area("AB"))) <= 1);
        assert!(center(area("Middle")).abs_diff(center(area("a|b"))) <= 1);
        assert_eq!(area("Count").x + area("Count").w, area("1").x + area("1").w);
        assert_eq!(area("1").x + area("1").w, area("209").x + area("209").w);
        assert_eq!(items.iter().filter(|p| matches!(p.paint, Paint::Rule)).count(), 4);
        let mut token = String::new();
        for (i, p) in items.iter().enumerate() {
            let Paint::Text { value, font, code, .. } = &p.paint else { continue };
            let a = p.area;
            assert_eq!(c.fit_text(*font, value, a.w - if *code { 10 } else { 0 }).0, value.len());
            for q in &items[..i] {
                let b = q.area;
                assert!(
                    a.x >= b.x + b.w || b.x >= a.x + a.w || a.y >= b.y + b.h || b.y >= a.y + a.h,
                    "{a:?} overlaps {b:?}"
                );
            }
            if a.y >= area("Café").y && a.y < area("After").y && value != "Café" && value != "8" {
                token.push_str(value);
            }
        }
        assert_eq!(token, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ");
    }
    assert_eq!(doc, src);
}

#[test]
fn fences_are_one_literal_block_and_never_make_links() {
    let source = "# C#\n   ````rust\n    a | b\n---|---\n```\n\n[plain](#/jobs)\n    ````\n- [go](#/notes)";
    let c = Canvas::new();
    let layout = Layout::new(&c, source, 400, &href);
    assert_eq!(layout.pieces.iter().filter(|p| matches!(p.paint, Paint::Panel)).count(), 1);
    assert_eq!(
        layout.pieces.iter().filter_map(text).collect::<Vec<_>>(),
        ["C#", "    a | b", "---|---", "```", "[plain](#/jobs)", "•", "go"]
    );
    assert_eq!(layout.pieces.iter().filter(|p| matches!(p.paint, Paint::Text { link: Some(_), .. })).count(), 1);
}

#[test]
fn adjacent_spans_and_unmatched_ticks_do_not_shift_following_code() {
    for src in ["`alpha``beta`, `gamma`", "`alpha`/`beta`, `gamma`", "`alpha` `beta` `gamma`"] {
        let runs = inline(&href, src);
        assert_eq!(runs.iter().filter(|r| r.code).map(|r| r.text).collect::<Vec<_>>(), ["alpha", "beta", "gamma"]);
        assert!(runs.iter().all(|r| !r.text.contains('`')));
    }
    let literal = inline(&href, "leave `unfinished");
    assert_eq!(literal[0].text, "leave `unfinished");
}

#[test]
fn hanging_tasks_and_paths_use_whole_segments() {
    let c = Canvas::new();
    let doc = "- [x] done\n  - [ ] `/observations/summer_morning/final.csv`\n\n# Wrap this title onto two lines\nbody";
    let layout = Layout::new(&c, doc, 180, &href);
    let tasks = layout
        .pieces
        .iter()
        .filter_map(|p| if let Paint::Task(done) = p.paint { Some((p.area.x, done)) } else { None })
        .collect::<Vec<_>>();
    assert_eq!(tasks, [(0, true), (20, false)]);
    let fragments: Vec<_> = layout
        .pieces
        .iter()
        .filter_map(|p| match &p.paint {
            Paint::Text { code: true, value, .. } => {
                assert_eq!(p.area.x, 44);
                Some(value.as_str())
            }
            _ => None,
        })
        .collect();
    assert!(fragments.len() > 1);
    assert_eq!(fragments.concat(), "/observations/summer_morning/final.csv");
    assert!(fragments[..fragments.len() - 1].iter().all(|s| s.ends_with(['/', '_', '.'])));
    let last = layout.pieces.last().unwrap();
    let title = &layout.pieces[layout.pieces.len() - 2];
    assert!(last.area.y - title.area.y - title.area.h >= 12);
}

#[test]
fn intrinsic_widths_pan_whole_tokens_and_keep_short_rows_compact() {
    let c = Canvas::new();
    let doc = "Label | Reading | Notes\n---|---|---\nA | 12 | LongUninterruptedIdentifierForNarrowTables\nB | 3 | A short comment\n\n```\n    really_long_function_name(another_long_argument)\n```";
    let layout = Layout::new(&c, doc, 220, &href);
    assert_eq!(layout.overflows.len(), 2);
    let area = |s| layout.pieces.iter().find(|p| text(p) == Some(s)).unwrap().area;
    assert!(area("LongUninterruptedIdentifierForNarrowTables").w > 220);
    assert!(area("    really_long_function_name(another_long_argument)").w > 220);
    assert_eq!(area("B").y - area("A").y, 35);
    assert_eq!(area("12").x + area("12").w, area("3").x + area("3").w);
}
