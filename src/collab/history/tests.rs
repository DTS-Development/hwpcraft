use craft_collab_ot::core::Doc;

use crate::collab::engine::tests::{exported_matches_state, Server, Site};
use crate::collab::object::tests::object_doc;
use crate::document_core::DocumentCore;
use crate::model::control::Control;

/// 글 두 문단과 그림 하나.
fn doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "첫째 문단").unwrap();
    core.split_paragraph_native(0, 0, 5, None).unwrap();
    core.insert_text_native(0, 1, 0, "둘째 문단").unwrap();
    core
}

/// 다 보내고 다 받는다. 상태가 모이고 저장본이 상태와 같다.
fn flush(server: &mut Server, all: &mut [&mut Site]) {
    for round in 0.. {
        assert!(round < 20, "맞춤이 끝나지 않는다");
        for (c, s) in all.iter_mut().enumerate() {
            server.send(c, s);
        }
        let mut moved = false;
        for (c, s) in all.iter_mut().enumerate() {
            while server.deliver(c, s) {
                moved = true;
            }
        }
        if !moved && all.iter().all(|s| !s.sc.has_pending()) {
            break;
        }
    }
    let first = all[0].st.canon();
    for s in all.iter_mut() {
        assert_eq!(s.st.canon(), first, "상태가 모이지 않았다");
        exported_matches_state(s, 0);
    }
}

fn texts(core: &DocumentCore) -> Vec<String> {
    core.document.sections[0]
        .paragraphs
        .iter()
        .map(|p| p.text.clone())
        .collect()
}

/// 되돌리기는 내 편집만 지운다: 남이 그 사이 친 글(같은 문단 포함)은 남고, 목록에는 내 단계만 있다.
#[test]
fn undo_removes_only_my_edit() {
    let (mut a, mut b) = (Site::with(0, doc()), Site::with(1, doc()));
    let mut server = Server { log: Vec::new() };
    a.edit(|c| {
        c.insert_text_native(0, 0, 2, "AA").unwrap();
    });
    b.edit(|c| {
        c.insert_text_native(0, 0, 0, "B").unwrap();
        c.insert_text_native(0, 1, 5, "끝").unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    assert_eq!(texts(&a.core), ["B첫째AA 문단", "둘째 문단끝"]);
    assert!(a.step_back(false));
    assert!(!a.hist.can_undo(), "남의 편집은 내 목록에 없다");
    flush(&mut server, &mut [&mut a, &mut b]);
    for s in [&a, &b] {
        assert_eq!(texts(&s.core), ["B첫째 문단", "둘째 문단끝"]);
    }
    // 다시 하기는 내 글을 같은 자리에 되살린다.
    assert!(a.step_back(true));
    flush(&mut server, &mut [&mut a, &mut b]);
    for s in [&a, &b] {
        assert_eq!(texts(&s.core), ["B첫째AA 문단", "둘째 문단끝"]);
    }
    assert!(b.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    assert_eq!(texts(&a.core), ["첫째AA 문단", "둘째 문단"]);
}

/// 남이 문단을 나누고 앞에 문단을 넣은 뒤에도 내 단계는 내 글만 정확히 되돌린다.
#[test]
fn undo_follows_remote_paragraph_changes() {
    let (mut a, mut b) = (Site::with(0, doc()), Site::with(1, doc()));
    let mut server = Server { log: Vec::new() };
    a.edit(|c| {
        c.insert_text_native(0, 1, 2, "★").unwrap();
    });
    a.edit(|c| {
        c.split_paragraph_native(0, 1, 3, None).unwrap();
    });
    b.edit(|c| {
        c.split_paragraph_native(0, 0, 2, None).unwrap();
    });
    b.edit(|c| {
        c.insert_text_native(0, 1, 0, "새").unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    assert_eq!(texts(&a.core), ["첫째", "새 문단", "둘째★", " 문단"]);
    assert!(a.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    assert_eq!(texts(&b.core), ["첫째", "새 문단", "둘째★ 문단"]);
    assert!(a.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    assert_eq!(texts(&b.core), ["첫째", "새 문단", "둘째 문단"]);
    assert!(!a.step_back(false));
}

/// 지운 개체는 되돌리면 같은 값으로 돌아오고(그림 자료 포함), 다시 하기로 다시 지워진다.
#[test]
fn undo_brings_back_a_deleted_object() {
    let (mut a, mut b) = (Site::with(0, object_doc()), Site::with(1, object_doc()));
    let mut server = Server { log: Vec::new() };
    let pic = |c: &DocumentCore| {
        c.document.sections[0]
            .paragraphs
            .iter()
            .flat_map(|p| p.controls.iter())
            .filter_map(|c| match c {
                Control::Picture(p) => Some((p.common.width, p.image_attr.bin_data_id)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let before = pic(&a.core);
    assert_eq!(before.len(), 1);
    a.edit(|c| {
        let at = c.document.sections[0].paragraphs[1]
            .controls
            .iter()
            .position(|c| matches!(c, Control::Picture(_)))
            .unwrap();
        c.delete_picture_control_native(0, 1, at).unwrap();
    });
    b.edit(|c| {
        c.insert_text_native(0, 0, 0, "앞").unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    assert!(pic(&b.core).is_empty());
    assert!(a.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    for s in [&a, &b] {
        assert_eq!(pic(&s.core).len(), 1, "그림이 돌아온다");
        assert_eq!(pic(&s.core)[0].0, before[0].0);
    }
    assert!(a.step_back(true));
    flush(&mut server, &mut [&mut a, &mut b]);
    assert!(pic(&b.core).is_empty());
}

/// 내가 바꾼 값을 남이 뒤에 또 바꿨으면 되돌리기는 그 값을 건드리지 않는다(남의 것이 이긴다). 다른 값은 되돌린다.
#[test]
fn undo_leaves_values_others_changed_later() {
    let (mut a, mut b) = (Site::with(0, doc()), Site::with(1, doc()));
    let mut server = Server { log: Vec::new() };
    a.edit(|c| {
        c.set_page_def_native(0, r#"{"marginLeft":5000,"marginTop":6000}"#)
            .unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    b.edit(|c| {
        c.set_page_def_native(0, r#"{"marginLeft":7000}"#).unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    let orig = doc().document.sections[0].section_def.page_def.margin_top;
    assert!(a.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    for s in [&a, &b] {
        let pd = &s.core.document.sections[0].section_def.page_def;
        assert_eq!((pd.margin_left, pd.margin_top), (7000, orig));
    }
}

/// 글자 모양 되돌리기: 남이 그 범위 안에 친 글은 남의 모양 그대로 남는다.
#[test]
fn undo_of_format_spares_text_typed_inside() {
    let (mut a, mut b) = (Site::with(0, doc()), Site::with(1, doc()));
    let mut server = Server { log: Vec::new() };
    a.edit(|c| {
        c.apply_char_format_native(0, 0, 0, 5, r#"{"bold":true}"#)
            .unwrap();
    });
    b.edit(|c| {
        c.insert_text_native(0, 0, 2, "중간").unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    assert!(a.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    let p = &a.core.document.sections[0].paragraphs[0];
    assert_eq!(p.text, "첫째중간 문단");
    let bold = |core: &DocumentCore, at: u32| {
        let p = &core.document.sections[0].paragraphs[0];
        let id = p
            .char_shapes
            .iter()
            .rev()
            .find(|r| r.start_pos <= at)
            .map(|r| r.char_shape_id)
            .unwrap();
        core.document.doc_info.char_shapes[id as usize].bold
    };
    for at in 0..7 {
        assert!(!bold(&a.core, at), "{at}번 글자가 굵다");
    }
}

/// 내가 만든 모양을 남이 받아 쓴 뒤 내가 되돌려도 남의 글이 쓰는 서식 내용은 남는다.
#[test]
fn undo_keeps_format_keys_others_use() {
    let (mut a, mut b) = (Site::with(0, doc()), Site::with(1, doc()));
    let mut server = Server { log: Vec::new() };
    a.edit(|c| {
        c.apply_char_format_native(0, 0, 0, 2, r#"{"bold":true,"italic":true}"#)
            .unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    b.edit(|c| {
        c.apply_char_format_native(0, 1, 0, 2, r#"{"bold":true,"italic":true}"#)
            .unwrap();
    });
    flush(&mut server, &mut [&mut a, &mut b]);
    assert!(a.step_back(false));
    flush(&mut server, &mut [&mut a, &mut b]);
    for s in [&a, &b] {
        let p = &s.core.document.sections[0].paragraphs[1];
        let cs = &s.core.document.doc_info.char_shapes[p.char_shapes[0].char_shape_id as usize];
        assert!(cs.bold && cs.italic, "남의 굵은 기울임이 남는다");
    }
}

/// 되돌리기는 서식 내용(`k:`)을 지우지 않는다.
#[test]
fn undo_never_deletes_format_keys() {
    let mut a = Site::with(0, doc());
    let before = a.st.reg.0.len();
    a.edit(|c| {
        c.apply_char_format_native(0, 0, 0, 2, r#"{"bold":true,"italic":true}"#)
            .unwrap();
    });
    let added = a.st.reg.0.len() - before;
    assert!(added > 0);
    assert!(a.step_back(false));
    assert_eq!(a.st.reg.0.len() - before, added, "열쇠는 남는다");
    exported_matches_state(&mut a, 0);
}

/// 남의 편집에 다 흡수되어 빈 단계는 건너뛰고 그 아래 단계를 되돌린다.
#[test]
fn undo_skips_an_empty_step() {
    let mut a = Site::with(0, doc());
    a.edit(|c| {
        c.insert_text_native(0, 0, 0, "AA").unwrap();
    });
    a.hist.push(Vec::new(), false);
    assert!(a.step_back(false), "빈 단계 아래 내 편집을 되돌린다");
    assert_eq!(texts(&a.core), ["첫째 문단", "둘째 문단"]);
    assert!(!a.hist.can_undo());
}

/// 되돌리기 단계는 상한까지만 쥐고 오래된 것부터 버린다.
#[test]
fn undo_keeps_at_most_max_steps() {
    let mut h = super::History::default();
    for _ in 0..super::MAX_STEPS + 50 {
        h.push(Vec::new(), false);
    }
    assert_eq!(h.undo.len(), super::MAX_STEPS);
}
