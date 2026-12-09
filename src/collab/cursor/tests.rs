use serde_json::Value;

use super::*;
use crate::collab::session::Session;

fn doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "가나다 abc").unwrap();
    core.split_paragraph_native(0, 0, 4, None).unwrap();
    core.create_table_native(0, 1, 0, 2, 2).unwrap();
    core
}

fn session(core: &mut DocumentCore) -> Session {
    let mut s = Session::start(core, 0, None, &Value::Null, false).unwrap();
    s.message(
        core,
        &serde_json::json!({ "type": "hwpcraft:collab-ids", "from": 1000, "count": 4096 }),
        0.0,
    );
    s
}

fn body(sec: usize, para: usize, off: usize) -> Place {
    Place { section_index: sec, paragraph_index: para, char_offset: off, ..Place::default() }
}

/// 본문 위치는 바이트 오프셋으로 갔다가 같은 자리로 돌아온다(한글 3바이트, 문단 끝·개체 embed 3).
/// 문서: "가나다 " / 표 / "" / "abc".
#[test]
fn body_places_round_trip() {
    let mut core = doc();
    let s = session(&mut core);
    let p = pos_of(&s.st, &core, &body(0, 0, 2)).unwrap();
    assert_eq!(p.p, 6);
    let q = pos_of(&s.st, &core, &body(0, 3, 1)).unwrap();
    assert_eq!(q.p, 10 + 3 + 3 + 3 + 3 + 1);
    for (place, pos) in [(body(0, 0, 2), p), (body(0, 3, 1), q)] {
        assert_eq!(place_of(&s.st, &core, &pos).unwrap(), place);
    }
    // 문단 끝을 넘으면 문단 끝.
    let end = pos_of(&s.st, &core, &body(0, 0, 99)).unwrap();
    assert_eq!(place_of(&s.st, &core, &end).unwrap(), body(0, 0, 4));
}

/// 표 칸 위치는 칸 스토리 열쇠로 가고 같은 칸으로 돌아온다.
#[test]
fn cell_places_round_trip() {
    let mut core = doc();
    let s = session(&mut core);
    let (pp, ci) = core.document.sections[0]
        .paragraphs
        .iter()
        .enumerate()
        .find_map(|(pi, p)| {
            p.controls
                .iter()
                .position(|c| matches!(c, Control::Table(_)))
                .map(|ci| (pi, ci))
        })
        .unwrap();
    let at = Place {
        parent_para_index: Some(pp),
        control_index: Some(ci),
        cell_index: Some(3),
        cell_para_index: Some(0),
        ..body(0, pp, 0)
    };
    let pos = pos_of(&s.st, &core, &at).unwrap();
    assert!(pos.k.starts_with("c:"));
    assert_eq!(place_of(&s.st, &core, &pos).unwrap(), at);
}

/// 받은 글 op는 같은 스토리의 위치를 민다(앞에 친 글만큼).
#[test]
fn remote_text_shifts_positions() {
    let mut a = doc();
    let mut b = doc();
    let mut sa = session(&mut a);
    let mut sb = session(&mut b);
    sa.tracked = vec![pos_of(&sa.st, &a, &body(0, 0, 2)).unwrap()];
    b.insert_text_native(0, 0, 0, "앞").unwrap();
    sb.edited(&mut b, false, 0.0);
    sb.pump(0.0);
    let m = sb
        .take_outbox()
        .into_iter()
        .find(|m| m["type"] == "hwpcraft:collab-changed")
        .unwrap();
    sa.message(
        &mut a,
        &serde_json::json!({ "type": "hwpcraft:collab-apply", "changes": [
            { "rev": 1, "baseRev": 0, "data": m["data"] }
        ] }),
        0.0,
    );
    assert_eq!(place_of(&sa.st, &a, &sa.tracked[0]).unwrap(), body(0, 0, 3));
}
