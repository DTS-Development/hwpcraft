use super::*;
use crate::document_core::DocumentCore;

fn blank() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core
}

fn body_delta(core: &DocumentCore) -> Delta {
    let mut next = 0u64;
    paras_to_delta(
        &core.document.sections[0].paragraphs,
        &RawIds,
        &mut |_, _, _| {
            next += 1;
            next
        },
    )
}

/// Delta 문서의 글자(embed는 `[o]`·`[p]`)를 차례로 이어 붙인다.
fn visible(d: &Delta) -> String {
    let mut s = String::new();
    for op in d.ops() {
        if let Op::Insert { ins, .. } = op {
            match ins {
                Insert::Text(t) => s.push_str(t),
                Insert::Embed(v) if v.get("o").is_some() => s.push_str("[o]"),
                Insert::Embed(_) => s.push_str("[p]"),
            }
        }
    }
    s
}

#[test]
fn blank_document_is_one_empty_paragraph_without_section_controls() {
    let core = blank();
    let p = &core.document.sections[0].paragraphs[0];
    assert!(
        p.controls
            .iter()
            .any(|c| matches!(c, Control::SectionDef(_))),
        "빈 문서 첫 문단에 구역 정의"
    );
    let d = body_delta(&core);
    assert_eq!(visible(&d), "[p]");
    assert_eq!(d.target_len(), 3);
}

#[test]
fn text_tabs_and_multibyte_round_trip_in_byte_units() {
    let mut core = blank();
    let text = "가나 abc😀\t끝";
    core.insert_text_native(0, 0, 0, text).unwrap();
    core.split_paragraph_native(0, 0, 3, None).unwrap();
    let d = body_delta(&core);
    assert_eq!(visible(&d), "가나 [p]abc😀\t끝[p]");
    // 길이: UTF-8 바이트 + 문단 끝 embed 둘.
    assert_eq!(d.target_len(), text.len() + 6);
    let paras = delta_to_paras(&d).unwrap();
    assert_eq!(paras.len(), 2);
    let mut again = Delta::new();
    for p in &paras {
        atoms_to_delta(p, &mut again);
    }
    assert_eq!(again, d);
}

#[test]
fn char_shape_runs_become_attributes_and_paragraph_end_carries_para_props() {
    let mut core = blank();
    core.insert_text_native(0, 0, 0, "abcdef").unwrap();
    core.apply_char_format_native(0, 0, 2, 4, r#"{"bold":true}"#)
        .unwrap();
    let p = &core.document.sections[0].paragraphs[0];
    let bold = p.char_shape_id_at(2).unwrap();
    let plain = p.char_shape_id_at(0).unwrap();
    assert_ne!(bold, plain);
    let atoms = para_atoms(p, &RawIds, &mut |_, _| 0);
    let cs: Vec<Value> = atoms
        .iter()
        .filter_map(|a| match a {
            Atom::Ch(_, at) => at.get(K_CHAR).cloned(),
            _ => None,
        })
        .collect();
    assert_eq!(
        cs,
        vec![
            json!(plain),
            json!(plain),
            json!(bold),
            json!(bold),
            json!(plain),
            json!(plain)
        ]
    );
    let Some(Atom::End(end)) = atoms.last() else {
        panic!("문단 끝")
    };
    assert_eq!(end.get(K_PARA), Some(&json!(p.para_shape_id)));
    assert_eq!(end.get(K_STYLE), Some(&json!(p.style_id)));
    // 세 덩어리로 묶인다(plain, bold, plain) + 문단 끝.
    let d = body_delta(&core);
    assert_eq!(d.ops().len(), 4);
}

#[test]
fn objects_sit_at_their_text_position() {
    let mut core = blank();
    core.insert_text_native(0, 0, 0, "앞뒤").unwrap();
    core.insert_footnote_native(0, 0, 1).unwrap();
    let p = &core.document.sections[0].paragraphs[0];
    assert!(p.controls.iter().any(|c| matches!(c, Control::Footnote(_))));
    let d = body_delta(&core);
    assert_eq!(visible(&d), "앞[o]뒤[p]");
    assert_eq!(obj_ids(&d), vec![1]);
}

#[test]
fn a_table_paragraph_has_one_object_embed() {
    let mut core = blank();
    core.insert_text_native(0, 0, 0, "표 앞").unwrap();
    core.create_table_native(0, 0, 3, 2, 2).unwrap();
    let d = body_delta(&core);
    let ids = obj_ids(&d);
    assert_eq!(ids.len(), 1, "표 embed 하나: {}", visible(&d));
    let paras = delta_to_paras(&d).unwrap();
    assert_eq!(paras.len(), core.document.sections[0].paragraphs.len());
}

#[test]
fn a_story_without_final_paragraph_end_is_closed() {
    let d = Delta::new().insert("ab", None);
    let paras = delta_to_paras(&d).unwrap();
    assert_eq!(
        paras,
        vec![vec![
            Atom::Ch('a', Attrs::new()),
            Atom::Ch('b', Attrs::new()),
            Atom::End(Attrs::new())
        ]]
    );
    assert!(delta_to_paras(&Delta::new().insert_embed(json!({"x": 1}), None)).is_err());
}
