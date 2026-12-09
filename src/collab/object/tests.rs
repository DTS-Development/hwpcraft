use super::*;
use crate::collab::story::{ctrl_kind, story_controls};
use crate::collab::formats::Keys;
use crate::model::control::Control;
use crate::document_core::hyperlink::HyperlinkTarget;
use crate::document_core::DocumentCore;

/// 코드로 만든 PNG(색이 다른 2x2).
pub(crate) fn png(seed: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(2, 2, |x, y| image::Rgb([seed, x as u8 * 100, y as u8 * 100]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// 표 밖 개체를 종류마다 하나씩 넣은 문서.
pub(crate) fn object_doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "링크 문단").unwrap();
    core.insert_hyperlink_native(&HyperlinkTarget::body(0, 0), 0, 2, "https://example.com/")
        .unwrap();
    core.split_paragraph_native(0, 0, 5, None).unwrap();
    core.insert_text_native(0, 1, 0, "개체 문서 0123456789 끝").unwrap();
    core.insert_picture_native(0, 1, 1, &[], &png(1), 3000, 2000, 2, 2, "png", "그림", None, None)
        .unwrap();
    core.create_shape_control_native(0, 1, 3, 4000, 3000, 100, 200, false, "Square", "rectangle", false, false, &[])
        .unwrap();
    core.create_shape_control_native(0, 1, 4, 4000, 3000, 0, 0, true, "Square", "textbox", false, false, &[])
        .unwrap();
    core.create_shape_control_native(0, 1, 5, 4000, 0, 0, 0, false, "Square", "line", false, false, &[])
        .unwrap();
    core.insert_equation_native(0, 1, 6, "x^2 over y", 1000, 0x0000ff).unwrap();
    core.insert_new_number_native(0, 1, 7, 5).unwrap();
    core.insert_footnote_native(0, 1, 8).unwrap();
    core.insert_endnote_native(0, 1, 9).unwrap();
    core.add_bookmark_native(0, 1, 10, "책갈피").unwrap();
    core.insert_ruby_native(0, 1, 11, r#"{"mainText":"본","rubyText":"덧","below":true,"styleId":null}"#)
        .unwrap();
    core.insert_char_overlap_native(0, 1, 12, r#"{"text":"12","shape":2,"innerSize":-1,"overlap":true}"#)
        .unwrap();
    core.create_header_footer_native(0, true, 0).unwrap();
    core.create_header_footer_native(0, false, 0).unwrap();
    core.set_page_hide_native(0, 1, true, false, false, false, false, true).unwrap();
    core.set_page_number_position_native(0, 4, 0, true).unwrap();
    // 숨은 설명은 넣는 명령이 없어 모델로 직접 넣는다(코덱이 지키는지 보려고).
    let p = &mut core.document.sections[0].paragraphs[0];
    let mut inner = crate::model::paragraph::Paragraph::new_empty();
    inner.insert_text_at(0, "숨은 설명");
    p.insert_control_at(
        p.controls.len(),
        5,
        Control::HiddenComment(Box::new(crate::model::control::HiddenComment {
            paragraphs: vec![inner],
        })),
        None,
    );
    core.insert_memo_json_native(0, 0, 3, 5, r#"{"author":"가","text":"메모 본문"}"#)
        .unwrap();
    // 메모가 적는 만든 시각을 고정한다(쪽마다 같은 파일을 연 것과 같게).
    for c in &mut core.document.sections[0].paragraphs[0].controls {
        if let Control::Field(f) = c {
            let mut t: Vec<&str> = f.command.split('/').collect();
            if t.len() > 4 {
                (t[3], t[4]) = ("0", "0");
                f.command = t.join("/");
            }
        }
    }
    core
}

fn story_objects(core: &DocumentCore) -> Vec<(Control, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    for p in &core.document.sections[0].paragraphs {
        for ci in story_controls(p) {
            out.push((p.controls[ci].clone(), p.ctrl_data_records.get(ci).cloned().flatten()));
        }
    }
    out
}

/// 개체 종류마다 레코드 코덱 왕복이 저장본이 지키는 필드를 모두 지키는지(결정 2: 잃는 종류만 Deserialize).
/// 기준은 저장본: 살아 있는 문서의 값 = 저장했다 다시 연 값, 다시 연 개체는 값에서 다시 만들어도 같다.
#[test]
fn record_codec_keeps_every_object_field() {
    let core = object_doc();
    let bytes = core.export_hwp_native().unwrap();
    let again = DocumentCore::from_bytes(&bytes).unwrap();
    let (ka, kb) = (Keys::new(&core.document), Keys::new(&again.document));
    let live = story_objects(&core);
    let saved = story_objects(&again);
    assert_eq!(live.len(), saved.len());
    let mut lost = Vec::new();
    for ((c, data), (s, sdata)) in live.iter().zip(&saved) {
        let k = ctrl_kind(c);
        let (v, _) = obj_value(c, data.as_deref(), &ka);
        assert_eq!(v, obj_value(s, sdata.as_deref(), &kb).0, "{k}: 살아 있는 값 ≠ 저장본 값");
        let (back, back_data) = from_value(&v, &kb).unwrap();
        assert_eq!(obj_value(&back, back_data.as_deref(), &kb).0, v, "{k} 멱등");
        // 봉인(원본 바이트를 다시 써도 되는지 표시)은 저장기가 다시 만든다.
        let unseal = |c: &Control| {
            let s = format!("{c:?}");
            let mut out = String::new();
            for (i, part) in s.split("_seal: Some(").enumerate() {
                if i == 0 {
                    out.push_str(part);
                } else {
                    out.push_str("_seal: None");
                    out.push_str(&part[part.find(')').map_or(0, |e| e + 1)..]);
                }
            }
            out
        };
        let (want, got) = (unseal(&canonical(s)), unseal(&canonical(&back)));
        if want != got || *sdata != back_data {
            lost.push((k, want, got));
        }
    }
    for (k, a, b) in &lost {
        let i = a.bytes().zip(b.bytes()).position(|(x, y)| x != y).unwrap_or(0);
        eprintln!("잃음 {k}: …{}… / …{}…", &a[i.saturating_sub(150)..(i + 150).min(a.len())], &b[i.saturating_sub(150)..(i + 150).min(b.len())]);
    }
    assert!(lost.is_empty(), "잃는 종류 {:?}", lost.iter().map(|l| l.0).collect::<Vec<_>>());
}

// ───────────────────────────── 동시 편집 ─────────────────────────────

use crate::collab::engine::tests::{exported_matches_state, run_sites, Server, Site};
use craft_collab_ot::core::Doc as _;
use craft_collab_ot::sim::Rng;
use serde_json::Value;

/// 본문 개체마다 (종류, 값) — 값은 그 문서 열쇠로 만든 것이라 문서마다 번호가 달라도 같다.
fn body_objects(core: &DocumentCore) -> Vec<(&'static str, Value)> {
    let keys = Keys::new(&core.document);
    story_objects(core)
        .iter()
        .map(|(c, d)| {
            // 표 칸 문단의 줄 배치는 조판 결과다(만든 쪽은 아직 짜지 않은 기본값, 받은 쪽은 짠 값).
            let mut c = c.clone();
            if let Control::Table(t) = &mut c {
                for cell in &mut t.cells {
                    for p in &mut cell.paragraphs {
                        p.line_segs.clear();
                    }
                }
            }
            (ctrl_kind(&c), obj_value(&c, d.as_deref(), &keys).0)
        })
        .collect()
}

/// 본문 (문단, controls 색인) 중 `want` 종류인 첫 개체.
fn find(core: &DocumentCore, want: &str) -> (usize, usize) {
    for (pi, p) in core.document.sections[0].paragraphs.iter().enumerate() {
        for ci in story_controls(p) {
            let c = &p.controls[ci];
            let k = match c {
                Control::Shape(_) => "shape",
                c => ctrl_kind(c),
            };
            if k == want {
                return (pi, ci);
            }
        }
    }
    panic!("{want} 개체가 없다");
}

type Edit = fn(&mut DocumentCore);

/// 두 쪽이 같은 문서에서 각자 고치고 주고받는다: 상태·개체가 모이고 저장본이 상태와 같다.
fn exchange(a_edits: &[Edit], b_edits: &[Edit]) -> (Site, Site) {
    let mut a = Site::with(0, object_doc());
    let mut b = Site::with(1, object_doc());
    for (s, edits) in [(&mut a, a_edits), (&mut b, b_edits)] {
        for e in edits {
            e(&mut s.core);
            let ops = s.capture();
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
    assert_eq!(body_objects(&a.core), body_objects(&b.core), "개체가 모이지 않았다");
    exported_matches_state(&mut a, 0);
    exported_matches_state(&mut b, 0);
    (a, b)
}

fn pic(core: &DocumentCore) -> &crate::model::image::Picture {
    let (pi, ci) = find(core, "pic");
    match &core.document.sections[0].paragraphs[pi].controls[ci] {
        Control::Picture(p) => p,
        _ => unreachable!(),
    }
}

/// 한 개체의 속성을 둘이 동시에 고치면 나중에 서버에 닿은 쪽 값으로 모인다(개체 값 하나가 LWW).
#[test]
fn concurrent_object_edits_converge_last_writer_wins() {
    let (a, _) = exchange(
        &[|c| {
            let (pi, ci) = find(c, "pic");
            c.set_picture_properties_native(0, pi, ci, r#"{"horzOffset":1000}"#)
                .unwrap();
        }],
        &[|c| {
            let (pi, ci) = find(c, "pic");
            c.set_picture_properties_native(0, pi, ci, r#"{"horzOffset":2000,"width":5000}"#)
                .unwrap();
        }],
    );
    // b가 나중에 보냈다.
    let p = pic(&a.core);
    assert_eq!((p.common.horizontal_offset, p.common.width), (2000, 5000));
}

/// 서로 다른 개체를 고치면 둘 다 남는다.
#[test]
fn edits_to_different_objects_both_survive() {
    let (a, _) = exchange(
        &[|c| {
            let (pi, ci) = find(c, "eqed");
            c.set_equation_properties_native(0, pi, ci, None, None, r#"{"script":"a over b"}"#)
                .unwrap();
        }],
        &[|c| {
            let (pi, ci) = find(c, "shape");
            c.set_shape_properties_native(0, pi, ci, r#"{"width":6000,"vertOffset":700}"#)
                .unwrap();
        }],
    );
    let (pi, ci) = find(&a.core, "eqed");
    match &a.core.document.sections[0].paragraphs[pi].controls[ci] {
        Control::Equation(e) => assert_eq!(e.script, "a over b"),
        _ => unreachable!(),
    }
    let (pi, ci) = find(&a.core, "shape");
    match &a.core.document.sections[0].paragraphs[pi].controls[ci] {
        Control::Shape(s) => assert_eq!(s.common().width, 6000),
        _ => unreachable!(),
    }
}

/// 원격이 넣은 새 그림·도형·수식·각주는 상태 값으로 만든다(그림 자료 바이트도 함께 온다).
#[test]
fn remote_new_objects_are_built_from_state() {
    let (_, b) = exchange(
        &[|c| {
            c.insert_picture_native(0, 0, 1, &[], &png(9), 2000, 2000, 2, 2, "png", "새 그림", None, None)
                .unwrap();
            c.insert_equation_native(0, 0, 2, "sqrt x", 1200, 0).unwrap();
            c.insert_footnote_native(0, 0, 3).unwrap();
            c.create_shape_control_native(0, 0, 4, 3000, 3000, 0, 0, false, "Square", "ellipse", false, false, &[])
                .unwrap();
        }],
        &[],
    );
    let want = png(9);
    assert!(
        b.core
            .document
            .bin_data_content
            .iter()
            .any(|c| *c.data.load_shared() == *want),
        "그림 자료가 오지 않았다"
    );
}

/// 메모는 메모마다 id를 가진 개체다(문단의 메모 목록을 한 값으로 두지 않는다). 같은 자리에 동시에 단
/// 메모 둘은 둘 다 남는다.
#[test]
fn concurrent_memos_at_same_spot_both_survive() {
    let memos = |core: &DocumentCore| -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = core.document.sections[0]
            .paragraphs
            .iter()
            .flat_map(|p| &p.controls)
            .filter_map(|c| match c {
                Control::Field(f) if f.field_type == crate::model::control::FieldType::Memo => {
                    Some((f.field_id, f.memo_index))
                }
                _ => None,
            })
            .collect();
        out.sort();
        out
    };
    let (a, b) = exchange(
        &[|c| {
            c.insert_memo_json_native(0, 0, 0, 2, r#"{"author":"가","text":"첫 메모"}"#)
                .unwrap();
        }],
        &[|c| {
            c.insert_memo_json_native(0, 0, 0, 2, r#"{"author":"나","text":"둘째 메모"}"#)
                .unwrap();
        }],
    );
    // 둘 다 남고, 각자 `최댓값 + 1`로 받은 필드 id·메모 번호는 겹치지 않게 다시 매겨진다.
    let got = memos(&a.core);
    assert_eq!(got.len(), memos(&object_doc()).len() + 2, "메모 둘이 다 남아야 한다: {got:?}");
    let mut ids: Vec<u32> = got.iter().map(|m| m.0).collect();
    let mut nums: Vec<u32> = got.iter().map(|m| m.1).collect();
    ids.dedup();
    nums.sort();
    nums.dedup();
    assert_eq!(ids.len(), got.len(), "필드 id가 겹친다: {got:?}");
    assert_eq!(nums.len(), got.len(), "메모 번호가 겹친다: {got:?}");
    assert_eq!(got, memos(&b.core));
}

/// 개체를 넣고 고치고 지우는 무작위 편집.
pub(crate) fn object_edit(core: &mut DocumentCore, rng: &mut Rng) {
    let paras = &core.document.sections[0].paragraphs;
    let pi = rng.below(paras.len());
    let len = paras[pi].text.chars().count();
    let off = rng.below(len + 1);
    let objs: Vec<(usize, usize, &'static str)> = paras
        .iter()
        .enumerate()
        .flat_map(|(pi, p)| {
            story_controls(p).into_iter().filter_map(move |ci| match &p.controls[ci] {
                Control::Picture(_) => Some((pi, ci, "pic")),
                Control::Shape(_) => Some((pi, ci, "shape")),
                Control::Equation(_) => Some((pi, ci, "eqed")),
                _ => None,
            })
        })
        .collect();
    let target = (!objs.is_empty()).then(|| objs[rng.below(objs.len())]);
    let n = rng.below(1000) as i32;
    let plain_paras: Vec<bool> = paras
        .iter()
        .map(|p| !p.controls.iter().any(|c| matches!(c, Control::Ruby(_) | Control::CharOverlap(_))))
        .collect();
    let plain = |pi: usize| plain_paras[pi];
    // 그릇 글: 각주(번호 자리표 뒤), 글상자, 머리말.
    let note = paras.iter().enumerate().find_map(|(pi, p)| {
        p.controls.iter().enumerate().find_map(|(ci, c)| match c {
            Control::Footnote(n) => Some((pi, ci, n.paragraphs[0].text.chars().count())),
            _ => None,
        })
    });
    let tb = paras.iter().enumerate().find_map(|(pi, p)| {
        p.controls.iter().enumerate().find_map(|(ci, c)| match c {
            Control::Shape(s) => s
                .drawing()
                .and_then(|d| d.text_box.as_ref())
                .map(|t| (pi, ci, t.paragraphs[0].text.chars().count())),
            _ => None,
        })
    });
    let word = ["가", "x", " "][rng.below(3)];
    let at = |len: usize, rng: &mut Rng| 1 + rng.below(len.max(1));
    let _ = match (rng.below(16), target) {
        // 구역: 여백 하나, 구역 정의 값(감추기·시작 쪽 번호), 쪽 테두리/배경, 단.
        (14, _) => {
            let m = ["marginLeft", "marginTop", "marginRight", "marginGutter"][rng.below(4)];
            core.set_page_def_native(0, &format!(r#"{{"{m}":{}}}"#, 3000 + n * 5))
        }
        (15, _) => match rng.below(3) {
            0 => core.set_section_def_native(
                0,
                &format!(r#"{{"hideHeader":{},"pageNum":{}}}"#, n % 2 == 0, n % 7),
            ),
            1 => core.set_page_border_fill_native(
                0,
                &format!(r##"{{"borderTop":{{"type":1,"width":{},"color":"#00{:02x}00"}},"spacingTop":{n}}}"##, n % 5, n % 256),
            ),
            _ => core.set_column_def_native(0, 1 + rng.below(3) as u16, 0, true, n as i16),
        },
        (11, _) if note.is_some() => {
            let (pi, ci, len) = note.unwrap();
            let off = at(len, rng);
            if rng.below(3) == 0 && len > off {
                core.delete_text_in_footnote_native(0, pi, ci, 0, off, 1)
            } else {
                core.insert_text_in_footnote_native(0, pi, ci, 0, off, word)
            }
        }
        (12, _) if tb.is_some() => {
            let (pi, ci, len) = tb.unwrap();
            let off = rng.below(len + 1);
            core.insert_text_in_cell_by_path(0, pi, &[(ci, 0, 0)], off, word)
        }
        (13, _) => core.insert_text_in_header_footer_native(0, true, 0, 0, 0, word),
        (0, _) => core.insert_text_native(0, pi, off, ["가", "x", " "][rng.below(3)]),
        (1, _) if len > off => core.delete_text_native(0, pi, off, 1 + rng.below((len - off).min(3))),
        (2, _) => core
            .insert_picture_native(0, pi, off, &[], &png(rng.below(3) as u8), 2000, 1500, 2, 2, "png", "", None, None)
            .map(|_| String::new()),
        (3, _) => core.insert_equation_native(0, pi, off, ["x", "y^2", "a over b"][rng.below(3)], 1000, 0),
        (4, _) => core.create_shape_control_native(0, pi, off, 3000, 2000, 0, 0, rng.below(2) == 0, "Square", "rectangle", false, false, &[]),
        (5, _) => core.insert_footnote_native(0, pi, off),
        // 문단 나누기·합치기: 개체와 누름틀 범위가 문단 사이를 옮겨 간다. 덧말·글자 겹침이 든 문단은
        // 빼 둔다: rhwp 문단 나누기가 그 문단의 컨트롤 자리를 어긋나게 남긴다(동시 편집과 무관한 문제).
        (9, _) if plain(pi) => core.split_paragraph_native(0, pi, off, None),
        (10, _) if pi + 1 < plain_paras.len() && plain(pi) && plain(pi + 1) => {
            core.merge_paragraph_native(0, pi)
        }
        (6..=8, Some((pi, ci, "pic"))) => core.set_picture_properties_native(
            0,
            pi,
            ci,
            &format!(r#"{{"horzOffset":{n},"width":{}}}"#, 1000 + n),
        ),
        (6..=8, Some((pi, ci, "shape"))) => core.set_shape_properties_native(
            0,
            pi,
            ci,
            &format!(r#"{{"vertOffset":{n},"rotationAngle":{}}}"#, n % 90),
        ),
        (6..=8, Some((pi, ci, _))) => core.set_equation_properties_native(
            0,
            pi,
            ci,
            None,
            None,
            &format!(r#"{{"script":"x^{n}","fontSize":{}}}"#, 800 + n),
        ),
        _ => Ok(String::new()),
    };
}

fn object_fuzz(seeds: std::ops::Range<u64>, sites: usize, steps: usize) {
    for seed in seeds {
        let all = run_sites(seed, sites, steps, object_doc, object_edit);
        for s in &all[1..] {
            assert_eq!(
                body_objects(&s.core),
                body_objects(&all[0].core),
                "seed {seed}: 개체가 모이지 않았다"
            );
        }
    }
}

#[test]
fn object_fuzz_two_sites() {
    object_fuzz(0..40, 2, 60);
}

#[test]
fn object_fuzz_three_sites() {
    object_fuzz(100..120, 3, 80);
}

/// 개체 그릇(각주·글상자·머리말/꼬리말·캡션) 글자. 문서 순서.
fn container_texts(core: &DocumentCore) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for p in &core.document.sections[0].paragraphs {
        for c in &p.controls {
            let kind = ctrl_kind(c);
            let mut c = c.clone();
            for (name, paras) in crate::collab::object::containers(&mut c) {
                let t: Vec<&str> = paras.iter().map(|p| p.text.as_str()).collect();
                out.push((format!("{kind}:{name}"), t.join("\n")));
            }
        }
    }
    out
}

fn container_text(core: &DocumentCore, at: &str) -> String {
    container_texts(core)
        .into_iter()
        .find(|(k, _)| k == at)
        .unwrap_or_else(|| panic!("{at} 그릇이 없다"))
        .1
}

/// 본문 첫 글상자 (문단, controls 색인).
fn textbox(core: &DocumentCore) -> (usize, usize) {
    for (pi, p) in core.document.sections[0].paragraphs.iter().enumerate() {
        for (ci, c) in p.controls.iter().enumerate() {
            if let Control::Shape(s) = c {
                if s.drawing().is_some_and(|d| d.text_box.is_some()) {
                    return (pi, ci);
                }
            }
        }
    }
    panic!("글상자가 없다");
}

/// 같은 각주·글상자·머리말에 두 쪽이 동시에 쓴 글은 둘 다 남는다(그릇 글은 그릇마다 스토리다).
#[test]
fn concurrent_container_text_edits_both_survive() {
    fn edit(c: &mut DocumentCore, s: &str) {
        let (fpi, fci) = find(c, "fn");
        c.insert_text_in_footnote_native(0, fpi, fci, 0, 2, s).unwrap();
        let (tpi, tci) = textbox(c);
        c.insert_text_in_cell_by_path(0, tpi, &[(tci, 0, 0)], 0, s).unwrap();
        c.insert_text_in_header_footer_native(0, true, 0, 0, 0, s).unwrap();
    }
    let (a, b) = exchange(&[|c| edit(c, "가")], &[|c| edit(c, "나")]);
    for (k, _) in [("fn:fn", 0), ("shape:tb", 0), ("head:hf", 0)] {
        let t = container_text(&a.core, k);
        assert!(t.contains('가') && t.contains('나'), "{k}: {t:?}");
        assert_eq!(t, container_text(&b.core, k), "{k}");
    }
}

/// 한쪽이 각주 글을 고치는 사이 다른 쪽이 그 각주를 지워도 모인다(각주는 지워진 채).
#[test]
fn container_edit_against_owner_delete_converges() {
    let (a, b) = exchange(
        &[|c| {
            let (pi, ci) = find(c, "fn");
            c.insert_text_in_footnote_native(0, pi, ci, 0, 2, "고친 각주").unwrap();
        }],
        &[|c| {
            let (pi, ci) = find(c, "fn");
            c.delete_footnote_native(0, pi, ci).unwrap();
        }],
    );
    for s in [&a, &b] {
        assert!(!container_texts(&s.core).iter().any(|(k, _)| k == "fn:fn"));
    }
}

/// 캡션 단 새 그림·표와 그 캡션 글이 다른 쪽에 그대로 온다.
#[test]
fn new_objects_with_captions_arrive_with_their_text() {
    let (a, b) = exchange(
        &[|c| {
            c.create_table_native(0, 0, 1, 2, 2).unwrap();
            let (pi, ci) = find(c, "tbl");
            c.set_table_properties_native(0, pi, ci, r#"{"hasCaption":true}"#).unwrap();
            c.insert_text_in_cell_native(0, pi, ci, 65534, 0, 0, "표 캡션 ").unwrap();
            c.insert_picture_native(0, 0, 0, &[], &png(5), 2000, 2000, 2, 2, "png", "", None, None)
                .unwrap();
            let (pi, ci) = find(c, "pic");
            c.set_picture_properties_native(0, pi, ci, r#"{"hasCaption":true}"#).unwrap();
            c.insert_text_in_cell_by_path(0, pi, &[(ci, 0, 0)], 0, "그림 캡션 ").unwrap();
        }],
        &[],
    );
    let texts = container_texts(&b.core);
    assert_eq!(texts, container_texts(&a.core));
    for want in ["표 캡션", "그림 캡션"] {
        assert!(texts.iter().any(|(_, t)| t.contains(want)), "{want}: {texts:?}");
    }
}

/// 각주 든 문단을 한쪽이 나누는 사이 다른 쪽이 그 각주 글을 고쳐도 둘 다 남는다.
#[test]
fn footnote_text_survives_split_of_its_paragraph() {
    let (a, b) = exchange(
        &[|c| {
            let (pi, _) = find(c, "fn");
            c.split_paragraph_native(0, pi, 2, None).unwrap();
        }],
        &[|c| {
            let (pi, ci) = find(c, "fn");
            c.insert_text_in_footnote_native(0, pi, ci, 0, 2, "각주 글").unwrap();
        }],
    );
    for s in [&a, &b] {
        assert!(container_text(&s.core, "fn:fn").contains("각주 글"));
    }
}

/// 개체 안 자동 번호(각주 번호·캡션 번호): (종류, number, assigned_number). 문서 순서.
fn numbers(core: &DocumentCore) -> Vec<(String, u16, u16)> {
    fn walk(paras: &[crate::model::paragraph::Paragraph], out: &mut Vec<(String, u16, u16)>) {
        for p in paras {
            for c in &p.controls {
                if let Control::AutoNumber(a) = c {
                    out.push((format!("{:?}", a.number_type), a.number, a.assigned_number));
                }
                let mut c = c.clone();
                for (_, inner) in crate::collab::object::containers(&mut c) {
                    walk(inner, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(&core.document.sections[0].paragraphs, &mut out);
    out
}

/// 두 쪽이 동시에 캡션 단 그림을 넣고 각주를 달아도 번호가 모이고, 새로 연 저장본의 번호와 같다.
#[test]
fn concurrent_captions_and_footnotes_number_alike() {
    fn add(c: &mut DocumentCore) {
        c.insert_picture_native(0, 0, 0, &[], &png(6), 2000, 2000, 2, 2, "png", "", None, None)
            .unwrap();
        let (pi, ci) = find(c, "pic");
        c.set_picture_properties_native(0, pi, ci, r#"{"hasCaption":true}"#).unwrap();
        c.insert_footnote_native(0, 0, 1).unwrap();
    }
    let (a, b) = exchange(&[add], &[add]);
    let na = numbers(&a.core);
    assert_eq!(na, numbers(&b.core));
    // 저장본은 표시 번호(assigned)를 번호 칸에 쓴다: 다시 열어 매긴 표시 번호가 같아야 한다.
    let shown = |n: Vec<(String, u16, u16)>| n.into_iter().map(|(k, _, s)| (k, s)).collect::<Vec<_>>();
    let bytes = a.core.export_hwp_native().unwrap();
    let again = DocumentCore::from_bytes(&bytes).unwrap();
    assert_eq!(shown(na), shown(numbers(&again)), "저장본을 다시 연 번호와 다르다");
}
