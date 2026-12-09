use crate::collab::engine::tests::{exported_matches_state, Server, Site};
use craft_collab_ot::core::Doc;
use crate::document_core::DocumentCore;
use crate::model::control::Control;
use crate::model::document::Section;

/// 글이 두 문단인 빈 문서.
fn section_doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "첫 문단 글").unwrap();
    core.split_paragraph_native(0, 0, 3, None).unwrap();
    core
}

type Edit = fn(&mut DocumentCore);

/// 두 쪽이 같은 문서에서 각자 고치고 주고받는다: 상태·구역이 모이고 저장본이 상태와 같다.
fn exchange(a_edits: &[Edit], b_edits: &[Edit]) -> (Site, Site) {
    let mut a = Site::with(0, section_doc());
    let mut b = Site::with(1, section_doc());
    for (s, edits) in [(&mut a, a_edits), (&mut b, b_edits)] {
        for e in edits {
            e(&mut s.core);
            let ops = s.capture();
            assert!(!ops.is_empty(), "편집이 op가 되지 않았다");
            s.sc.local_edit(ops);
        }
    }
    let mut server = Server { log: Vec::new() };
    loop {
        let n = server.log.len();
        server.send(0, &mut a);
        server.send(1, &mut b);
        while server.deliver(0, &mut a) {}
        while server.deliver(1, &mut b) {}
        if server.log.len() == n && !a.sc.has_pending() && !b.sc.has_pending() {
            break;
        }
    }
    assert_eq!(a.st.canon(), b.st.canon(), "상태가 모이지 않았다");
    for s in [&a, &b] {
        // 구역 정의 두 벌(조판용·저장용)이 같은 값이다.
        let sec = &s.core.document.sections[0];
        assert_eq!(head_def(sec), view(&sec.section_def), "구역 정의 두 벌이 갈렸다");
    }
    assert_eq!(
        view(&a.core.document.sections[0].section_def),
        view(&b.core.document.sections[0].section_def),
        "구역이 모이지 않았다"
    );
    exported_matches_state(&mut a, 0);
    exported_matches_state(&mut b, 0);
    (a, b)
}

fn view(sd: &crate::model::document::SectionDef) -> String {
    let pd = &sd.page_def;
    format!(
        "{:?} {} {} {} {:?} {:?}",
        [pd.width, pd.height, pd.margin_left, pd.margin_top, pd.margin_bottom, pd.attr],
        sd.flags,
        sd.page_num,
        sd.hide_header,
        (sd.page_border_fill.spacing_left, sd.page_border_fill.border_fill_id != 0),
        sd.extra_page_border_fills.len(),
    )
}

fn head_def(sec: &Section) -> String {
    sec.paragraphs[0]
        .controls
        .iter()
        .find_map(|c| match c {
            Control::SectionDef(sd) => Some(view(sd)),
            _ => None,
        })
        .expect("첫 문단 구역 정의")
}

fn margins(core: &DocumentCore) -> (u32, u32) {
    let pd = &core.document.sections[0].section_def.page_def;
    (pd.margin_left, pd.margin_top)
}

/// 왼쪽·위 여백을 동시에 고치면 둘 다 남는다(여백마다 레지스터).
#[test]
fn concurrent_page_margin_edits_both_survive() {
    let (a, b) = exchange(
        &[|c| {
            c.set_page_def_native(0, r#"{"marginLeft":5000}"#).unwrap();
        }],
        &[|c| {
            c.set_page_def_native(0, r#"{"marginTop":7000}"#).unwrap();
        }],
    );
    assert_eq!(margins(&a.core), (5000, 7000));
    assert_eq!(margins(&b.core), (5000, 7000));
}

/// 같은 여백을 동시에 고치면 나중에 서버에 닿은 쪽 값으로 모인다.
#[test]
fn same_margin_last_writer_wins() {
    let (a, _) = exchange(
        &[|c| {
            c.set_page_def_native(0, r#"{"marginLeft":5000,"landscape":true}"#)
                .unwrap();
        }],
        &[|c| {
            c.set_page_def_native(0, r#"{"marginLeft":6000}"#).unwrap();
        }],
    );
    let pd = &a.core.document.sections[0].section_def.page_def;
    assert_eq!(pd.margin_left, 6000);
    assert!(pd.landscape, "다른 값(용지 방향)은 남는다");
}

/// 새 테두리/배경을 만드는 쪽 테두리 편집과 구역 정의 편집(감추기·시작 쪽 번호)이 함께 남는다.
#[test]
fn page_border_and_section_def_edits_both_survive() {
    let (a, _) = exchange(
        &[|c| {
            c.set_page_border_fill_native(
                0,
                r##"{"borderLeft":{"type":1,"width":3,"color":"#ff0000"},"spacingLeft":1200}"##,
            )
            .unwrap();
        }],
        &[|c| {
            c.set_section_def_native(0, r#"{"hideHeader":true,"pageNum":5}"#)
                .unwrap();
        }],
    );
    let sd = &a.core.document.sections[0].section_def;
    assert!(sd.hide_header);
    assert_eq!(sd.page_num, 5);
    assert_eq!(sd.page_border_fill.spacing_left, 1200);
    let bf = sd.page_border_fill.border_fill_id;
    assert!(bf != 0, "테두리/배경 참조");
    let b = &a.core.document.doc_info.border_fills[bf as usize - 1];
    assert_eq!(b.borders[0].color & 0xff, 0xff, "받은 쪽에 새 테두리/배경이 들어왔다");
}

/// 단 정의를 바꾸는 동안 첫 문단 글을 고쳐도 구역 머리 정의가 흐트러지지 않는다.
#[test]
fn column_change_with_text_in_first_paragraph() {
    let (a, b) = exchange(
        &[|c| {
            c.set_column_def_native(0, 2, 0, true, 1000).unwrap();
        }],
        &[|c| {
            c.insert_text_native(0, 0, 0, "앞").unwrap();
        }],
    );
    for s in [&a, &b] {
        let p = &s.core.document.sections[0].paragraphs[0];
        let cols: Vec<u16> = p
            .controls
            .iter()
            .filter_map(|c| match c {
                Control::ColumnDef(cd) => Some(cd.column_count),
                _ => None,
            })
            .collect();
        assert_eq!(cols, vec![2]);
        assert!(p.text.starts_with("앞첫"));
    }
}

/// 원격이 첫 문단 맨 앞에서 문단을 나누어도 구역 정의·단 정의는 첫 문단에 남는다(저장본에 구역 정의가 둘
/// 생기지 않는다).
#[test]
fn split_at_document_start_keeps_section_head() {
    let (a, b) = exchange(
        &[|c| {
            c.split_paragraph_native(0, 0, 0, None).unwrap();
        }],
        &[|c| {
            c.set_page_def_native(0, r#"{"marginLeft":4000}"#).unwrap();
        }],
    );
    for s in [&a, &b] {
        let ps = &s.core.document.sections[0].paragraphs;
        let defs: Vec<usize> = ps
            .iter()
            .map(|p| {
                p.controls
                    .iter()
                    .filter(|c| matches!(c, Control::SectionDef(_) | Control::ColumnDef(_)))
                    .count()
            })
            .collect();
        assert_eq!(defs[0], 2, "첫 문단에 구역·단 정의: {defs:?}");
        assert!(defs[1..].iter().all(|&n| n == 0), "{defs:?}");
        assert_eq!(ps[0].text, "");
        assert_eq!(ps[1].text, "첫 문");
    }
}
