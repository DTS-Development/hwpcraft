use super::*;
use crate::collab::engine::{body_key, capture, open_state, SECS};
use crate::collab::state::Counter;
use crate::document_core::DocumentCore;

/// 표 하나(2행 3열, 칸마다 글)가 든 문서.
pub(crate) fn table_doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "표 앞").unwrap();
    core.create_table_native(0, 0, 3, 2, 3).unwrap();
    let (pi, ci) = find_table(&core);
    for cell in 0..6 {
        core.insert_text_in_cell_native(0, pi, ci, cell, 0, 0, &format!("칸{cell}"))
            .unwrap();
    }
    core
}

/// 본문 첫 표의 (문단, controls 색인).
pub(crate) fn find_table(core: &DocumentCore) -> (usize, usize) {
    for (pi, p) in core.document.sections[0].paragraphs.iter().enumerate() {
        for (ci, c) in p.controls.iter().enumerate() {
            if matches!(c, Control::Table(_)) {
                return (pi, ci);
            }
        }
    }
    panic!("표가 없다");
}

/// 상태가 정하는 표 모습(id 없이): 본문 표마다 (행 수, 열 수, 앵커마다 (자리, 글, 속성), 표 속성).
type TableView = (
    usize,
    usize,
    Vec<(Anchor, String, Vec<Value>)>,
    Vec<Option<Value>>,
);

pub(crate) fn view(st: &HwpDoc, keys: &Keys) -> Vec<TableView> {
    let sid = st.seq_ids(SECS)[0];
    let story = st.story(&body_key(sid));
    let mut out = Vec::new();
    // 본문의 표 embed만(이 시험 문서의 다른 개체는 표가 아니다).
    for id in obj_ids(&story) {
        if st.seq_ids(&rows_key(id)).is_empty() && st.seq_ids(&cols_key(id)).is_empty() {
            continue;
        }
        let lay = Layout::of(st, id);
        let cells = lay
            .anchors
            .iter()
            .map(|&a| {
                let d = st.story(&cell_key(lay.rows[a.0], lay.cols[a.1]));
                let props = CELL_PROPS
                    .iter()
                    .map(|n| lay.prop(st, a, n, keys))
                    .collect();
                (a, story_sig(&d), props)
            })
            .collect();
        let tp = TABLE_PROPS
            .iter()
            .map(|n| st.reg.0.get(&table_reg(id, n)).cloned())
            .collect();
        out.push((lay.rows.len(), lay.cols.len(), cells, tp));
    }
    out
}

type Cmd = (&'static str, fn(&mut DocumentCore, usize, usize));

/// 표를 고치는 명령마다 하나.
fn commands() -> Vec<Cmd> {
    vec![
        ("행 위에 넣기", |c, p, i| {
            c.insert_table_row_native(0, p, i, 0, false).unwrap();
        }),
        ("행 아래 넣기", |c, p, i| {
            c.insert_table_row_native(0, p, i, 1, true).unwrap();
        }),
        ("열 오른쪽 넣기", |c, p, i| {
            c.insert_table_column_native(0, p, i, 0, true).unwrap();
        }),
        ("열 왼쪽 넣기", |c, p, i| {
            c.insert_table_column_native(0, p, i, 2, false).unwrap();
        }),
        ("행 지우기", |c, p, i| {
            c.delete_table_row_native(0, p, i, 1).unwrap();
        }),
        ("열 지우기", |c, p, i| {
            c.delete_table_column_native(0, p, i, 1).unwrap();
        }),
        ("칸 합치기", |c, p, i| {
            c.merge_table_cells_native(0, p, i, 0, 0, 1, 1).unwrap();
        }),
        ("합친 칸 나누기", |c, p, i| {
            c.merge_table_cells_native(0, p, i, 0, 1, 1, 2).unwrap();
            c.split_table_cell_native(0, p, i, 0, 1).unwrap();
        }),
        ("칸 글", |c, p, i| {
            c.insert_text_in_cell_native(0, p, i, 4, 0, 1, "더")
                .unwrap();
        }),
        ("칸 여백", |c, p, i| {
            c.set_cell_properties_native(0, p, i, 1, r#"{"paddingLeft":300,"paddingTop":200}"#)
                .unwrap();
        }),
        ("칸 세로 정렬", |c, p, i| {
            c.set_cell_properties_native(0, p, i, 2, r#"{"verticalAlign":2}"#)
                .unwrap();
        }),
        ("칸 머리", |c, p, i| {
            c.set_cell_properties_native(0, p, i, 0, r#"{"isHeader":true}"#)
                .unwrap();
        }),
        ("칸 글 방향", |c, p, i| {
            c.set_cell_properties_native(0, p, i, 3, r#"{"textDirection":1}"#)
                .unwrap();
        }),
        ("칸 이름", |c, p, i| {
            c.set_cell_properties_native(0, p, i, 3, r#"{"fieldName":"이름"}"#)
                .unwrap();
        }),
        ("칸 테두리", |c, p, i| {
            c.set_cell_properties_native(
                0,
                p,
                i,
                5,
                r##"{"fillType":"solid","fillColor":"#ffcc00"}"##,
            )
            .unwrap();
        }),
        ("열 너비", |c, p, i| {
            c.set_table_column_widths_native(0, p, i, vec![5000, 6000, 7000])
                .unwrap();
        }),
        ("칸 크기", |c, p, i| {
            let r = c
                .resize_table_cell_native(0, p, i, 0, 0, false, true)
                .unwrap();
            assert!(!r.contains("false"), "{r}");
        }),
        ("표 여백", |c, p, i| {
            c.set_table_properties_native(0, p, i, r#"{"paddingLeft":200,"cellSpacing":50}"#)
                .unwrap();
        }),
        ("표 머리 반복", |c, p, i| {
            c.set_table_properties_native(0, p, i, r#"{"repeatHeader":true,"pageBreak":2}"#)
                .unwrap();
        }),
        ("표 위치", |c, p, i| {
            c.set_table_properties_native(0, p, i, r#"{"treatAsChar":false,"horzOffset":500}"#)
                .unwrap();
        }),
        ("새 표", |c, _, _| {
            c.create_table_native(0, 0, 0, 1, 2).unwrap();
        }),
        ("표 지우기", |c, p, i| {
            c.delete_table_control_native(0, p, i).unwrap();
        }),
    ]
}

/// 명령마다: 연 상태는 잡을 것이 없고, 명령 뒤 잡은 상태는 그 문서를 새로 연 상태와 표 모습이 같고,
/// 한 번 더 잡으면 비고, 저장했다 다시 열어도 잡을 것이 없다. 실패는 모아서 한 번에 알린다.
#[test]
fn every_table_command_is_captured_and_survives_saving() {
    let mut bad = Vec::new();
    for (name, cmd) in commands() {
        if let Err(e) = check_command(cmd) {
            bad.push(format!("{name}: {e}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn check_command(cmd: fn(&mut DocumentCore, usize, usize)) -> Result<(), String> {
    let mut core = table_doc();
    let mut st = open_state(&mut core, &mut Counter(0))?;
    let ops = capture(&mut st, &mut core, &mut Counter(1_000_000))?;
    if !ops.is_empty() {
        return Err(format!("연 뒤 잡을 것이 있다 {ops:?}"));
    }
    let (p, i) = find_table(&core);
    cmd(&mut core, p, i);
    if capture(&mut st, &mut core, &mut Counter(1_000_000))?.is_empty() {
        return Err("잡은 것이 없다".into());
    }
    let ops = capture(&mut st, &mut core, &mut Counter(2_000_000))?;
    if !ops.is_empty() {
        return Err(format!("두 번 잡혔다 {ops:?}"));
    }
    let fresh = open_state(&mut core, &mut Counter(0))?;
    let keys = Keys::new(&core.document);
    if view(&st, &keys) != view(&fresh, &keys) {
        return Err("새로 연 상태와 표 모습이 다르다".into());
    }
    let bytes = core.export_hwp_native().map_err(|e| e.to_string())?;
    let mut again = DocumentCore::from_bytes(&bytes).map_err(|e| e.to_string())?;
    let ops = capture(&mut st.clone(), &mut again, &mut Counter(3_000_000))?;
    if !ops.is_empty() {
        return Err(format!("저장본이 상태와 다르다 {ops:?}"));
    }
    Ok(())
}

/// 합친 칸 글이 늘어 표가 커졌다가 글을 지워 줄어도 저장본과 상태가 같다(저장 때 키운 높이는 줄지 않는다).
#[test]
fn a_grown_table_that_shrinks_still_matches_its_saved_copy() {
    let mut core = table_doc();
    let mut st = open_state(&mut core, &mut Counter(0)).unwrap();
    let (p, i) = find_table(&core);
    core.merge_table_cells_native(0, p, i, 0, 0, 1, 1).unwrap();
    assert!(!capture(&mut st, &mut core, &mut Counter(1_000_000))
        .unwrap()
        .is_empty());
    let cell = &core.document.sections[0].paragraphs[p].controls[i];
    let Control::Table(t) = cell else { panic!() };
    let n = t.cells[0].paragraphs.len();
    for _ in 1..n {
        core.merge_paragraph_in_cell_native(0, p, i, 0, 1).unwrap();
    }
    core.delete_text_in_cell_native(0, p, i, 0, 0, 0, 2)
        .unwrap();
    capture(&mut st, &mut core, &mut Counter(2_000_000)).unwrap();
    let bytes = core.export_hwp_native().unwrap();
    let mut again = DocumentCore::from_bytes(&bytes).unwrap();
    let ops = capture(&mut st.clone(), &mut again, &mut Counter(3_000_000)).unwrap();
    assert!(ops.is_empty(), "저장본이 상태와 다르다 {ops:?}");
}

#[test]
fn spans_are_clipped_by_the_table_and_earlier_anchors() {
    let mut st = HwpDoc::default();
    use craft_collab_ot::core::Doc;
    for (k, n) in [(rows_key(1), 3u64), (cols_key(1), 3)] {
        for i in 0..n {
            st.apply(&seq_op(
                k.clone(),
                SeqOp::Ins {
                    i: i as usize,
                    id: 10 + i,
                    v: json!({}),
                },
            ))
            .unwrap();
        }
    }
    // (0,1)이 2x2, (1,0)이 1x3을 바라면 (1,0)은 (1,1)에서 막혀 1x1이 된다. (2,2)의 5x5는 표에서 잘린다.
    for (r, c, s) in [(10, 11, [2, 2]), (11, 10, [1, 3]), (12, 12, [5, 5])] {
        st.apply(&HwpOp::Reg(RegOp::set(cell_reg(r, c, "span"), json!(s))))
            .unwrap();
    }
    let lay = Layout::of(&st, 1);
    assert_eq!(
        lay.anchors,
        vec![
            (0, 0, 1, 1),
            (0, 1, 2, 2),
            (1, 0, 1, 1),
            (2, 0, 1, 1),
            (2, 1, 1, 1),
            (2, 2, 1, 1)
        ]
    );
}
