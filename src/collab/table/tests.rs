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
                let d = cell_story(st, &cell_key(lay.rows[a.0], lay.cols[a.1]), keys);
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
        return Err(format!(
            "새로 연 상태와 표 모습이 다르다\n{:?}\n{:?}",
            view(&st, &keys),
            view(&fresh, &keys)
        ));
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

// ───────────────────────────── d2: 받기 ─────────────────────────────

use crate::collab::engine::tests::{run_sites, Server, Site};
use craft_collab_ot::core::Doc as _;
use craft_collab_ot::sim::Rng;

/// 문서의 표마다(속 표 포함, 문서 차례) 모습: (행 수, 열 수, 칸마다 (자리, span, 글, 크기·여백·정렬·테두리)).
type DocTable = (u16, u16, Vec<(u16, u16, u16, u16, Vec<String>, String)>);

fn doc_tables(core: &DocumentCore) -> Vec<DocTable> {
    fn walk(paras: &[Paragraph], out: &mut Vec<DocTable>) {
        for p in paras {
            for c in &p.controls {
                let Control::Table(t) = c else { continue };
                let cells = t
                    .cells
                    .iter()
                    .map(|c| {
                        let looks = format!(
                            "{} {} {:?} {} {:?} {} {}",
                            c.width,
                            c.height,
                            (c.padding.left, c.padding.top),
                            c.border_fill_id,
                            c.vertical_align,
                            c.is_header,
                            c.text_direction
                        );
                        (
                            c.row,
                            c.col,
                            c.row_span,
                            c.col_span,
                            c.paragraphs.iter().map(|p| p.text.clone()).collect(),
                            looks,
                        )
                    })
                    .collect();
                out.push((t.row_count, t.col_count, cells));
                for cell in &t.cells {
                    walk(&cell.paragraphs, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(&core.document.sections[0].paragraphs, &mut out);
    out
}

/// 표 칸이 격자를 빈틈·겹침 없이 덮는다.
fn assert_rectangular(core: &DocumentCore) {
    for (nr, nc, cells) in doc_tables(core) {
        let mut hit = vec![0u8; nr as usize * nc as usize];
        for (r, c, rs, cs, ..) in &cells {
            for y in *r..r + rs {
                for x in *c..c + cs {
                    assert!(y < nr && x < nc, "칸이 표 밖이다 {cells:?}");
                    hit[y as usize * nc as usize + x as usize] += 1;
                }
            }
        }
        assert!(
            hit.iter().all(|&h| h == 1),
            "직사각형이 아니다 {nr}x{nc} {cells:?}"
        );
    }
}

type Edit = fn(&mut DocumentCore);

/// 두 사이트가 각자 고치고 서로 다 받은 뒤 모인 문서.
/// 편집 하나마다 곧바로 뽑는다(편집기가 명령마다 뽑는 것과 같다).
fn exchange(a_edits: &[Edit], b_edits: &[Edit]) -> (Site, Site) {
    let mut a = Site::with(0, table_doc());
    let mut b = Site::with(1, table_doc());
    for (s, edits) in [(&mut a, a_edits), (&mut b, b_edits)] {
        for e in edits {
            e(&mut s.core);
            let ops = s.capture();
            s.sc.local_edit(ops);
        }
    }
    let mut server = Server { log: Vec::new() };
    // 받은 뒤 표 개체 속성 맞춤을 보낼 수 있으니 더 보낼 것이 없을 때까지 주고받는다.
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
    assert_eq!(
        doc_tables(&a.core),
        doc_tables(&b.core),
        "표가 모이지 않았다"
    );
    assert_rectangular(&a.core);
    (a, b)
}

/// 한쪽은 행을, 다른 쪽은 열을 넣고 칸에 글을 쓴다: 둘 다 3x4 직사각형, 만난 칸은 빈 칸, 글은 그대로.
#[test]
fn concurrent_row_and_column_inserts_stay_rectangular() {
    let (a, _) = exchange(
        &[
            |c| {
                let (p, i) = find_table(c);
                c.insert_table_row_native(0, p, i, 0, true).unwrap();
            },
            |c| {
                let (p, i) = find_table(c);
                c.insert_text_in_cell_native(0, p, i, 0, 0, 0, "가")
                    .unwrap();
            },
        ],
        &[
            |c| {
                let (p, i) = find_table(c);
                c.insert_table_column_native(0, p, i, 2, true).unwrap();
            },
            |c| {
                let (p, i) = find_table(c);
                c.insert_text_in_cell_native(0, p, i, 1, 0, 0, "나")
                    .unwrap();
            },
        ],
    );
    let t = &doc_tables(&a.core)[0];
    assert_eq!((t.0, t.1), (3, 4));
    let texts: Vec<String> = t.2.iter().map(|c| c.4.concat()).collect();
    assert!(texts.contains(&"가칸0".to_string()), "{texts:?}");
    assert!(texts.contains(&"나칸1".to_string()), "{texts:?}");
}

/// 한쪽이 합치는 동안 다른 쪽이 합쳐지는 자리 사이에 행을 넣어도 표는 직사각형이다.
#[test]
fn merge_against_row_insert_stays_rectangular() {
    exchange(
        &[|c| {
            let (p, i) = find_table(c);
            c.merge_table_cells_native(0, p, i, 0, 0, 1, 1).unwrap();
        }],
        &[
            |c| {
                let (p, i) = find_table(c);
                c.insert_table_row_native(0, p, i, 0, true).unwrap();
            },
            |c| {
                let (p, i) = find_table(c);
                c.delete_table_column_native(0, p, i, 1).unwrap();
            },
        ],
    );
}

/// 두 쪽이 서로 다른 행을 지워 행이 하나도 없으면 빈 칸 하나 표가 되고, 그래도 상태와 같다.
#[test]
fn deleting_every_row_leaves_a_placeholder_cell() {
    let (a, _) = exchange(
        &[|c| {
            let (p, i) = find_table(c);
            c.delete_table_row_native(0, p, i, 0).unwrap();
        }],
        &[|c| {
            let (p, i) = find_table(c);
            c.delete_table_row_native(0, p, i, 1).unwrap();
        }],
    );
    let t = &doc_tables(&a.core)[0];
    assert_eq!((t.0, t.1, t.2.len()), (1, 1, 1));
}

/// 한쪽이 새 표와 칸 속 표를 넣으면 다른 쪽에 같은 표가 생긴다.
#[test]
fn new_and_nested_tables_travel() {
    let (a, _) = exchange(
        &[
            |c| {
                c.create_table_native(0, 0, 0, 2, 2).unwrap();
            },
            |c| {
                let (p, i) = find_table(c);
                c.insert_text_in_cell_native(0, p, i, 3, 0, 0, "새 표")
                    .unwrap();
            },
            |c| {
                let (p, i) = find_table(c);
                c.create_table_in_cell_by_path_native(
                    0,
                    p,
                    &[(i, 0, 0)],
                    0,
                    1,
                    2,
                    None,
                    None,
                    true,
                )
                .unwrap();
            },
        ],
        &[|c| {
            let (p, i) = find_table(c);
            c.insert_text_in_cell_native(0, p, i, 2, 0, 0, "옛 표")
                .unwrap();
        }],
    );
    assert_eq!(doc_tables(&a.core).len(), 3);
}

/// 표를 고치는 명령 하나를 마구 고른다(본문 글도 가끔).
pub(crate) fn random_table_edit(core: &mut DocumentCore, rng: &mut Rng) {
    const BITS: [&str; 4] = ["a", "가", "😀", " "];
    let Some((p, i)) = core.document.sections[0]
        .paragraphs
        .iter()
        .enumerate()
        .find_map(|(pi, para)| {
            para.controls
                .iter()
                .position(|c| matches!(c, Control::Table(_)))
                .map(|ci| (pi, ci))
        })
    else {
        let _ = core.create_table_native(0, 0, 0, 2, 2);
        return;
    };
    let Control::Table(t) = &core.document.sections[0].paragraphs[p].controls[i] else {
        unreachable!()
    };
    let (nr, nc, n) = (t.row_count, t.col_count, t.cells.len());
    let cell = rng.below(n);
    let clen = t.cells[cell].paragraphs[0].text.chars().count();
    let r = rng.below(nr as usize) as u16;
    let c = rng.below(nc as usize) as u16;
    let _ = match rng.below(14) {
        0..=2 => core.insert_text_in_cell_native(
            0,
            p,
            i,
            cell,
            0,
            rng.below(clen + 1),
            BITS[rng.below(BITS.len())],
        ),
        3 if clen > 0 => core.delete_text_in_cell_native(0, p, i, cell, 0, rng.below(clen), 1),
        4 if nr < 6 => core.insert_table_row_native(0, p, i, r, rng.chance(1, 2)),
        5 if nc < 6 => core.insert_table_column_native(0, p, i, c, rng.chance(1, 2)),
        6 if nr > 1 => core.delete_table_row_native(0, p, i, r),
        7 if nc > 1 => core.delete_table_column_native(0, p, i, c),
        8 => {
            let er = (r + rng.below(2) as u16).min(nr - 1);
            let ec = (c + rng.below(2) as u16).min(nc - 1);
            core.merge_table_cells_native(0, p, i, r, c, er, ec)
        }
        9 => core.split_table_cell_native(0, p, i, r, c),
        10 => core.set_cell_properties_native(
            0,
            p,
            i,
            cell,
            &format!(
                r#"{{"verticalAlign":{},"paddingLeft":{}}}"#,
                rng.below(3),
                100 * rng.below(5)
            ),
        ),
        11 => core.set_table_properties_native(
            0,
            p,
            i,
            &format!(r#"{{"cellSpacing":{}}}"#, 10 * rng.below(4)),
        ),
        12 => core.insert_text_native(0, 0, 0, BITS[rng.below(BITS.len())]),
        _ => Ok(String::new()),
    };
}

fn fuzz(seed: u64, sites: usize, steps: usize) {
    let all = run_sites(seed, sites, steps, table_doc, random_table_edit);
    for s in &all[1..] {
        assert_eq!(
            doc_tables(&s.core),
            doc_tables(&all[0].core),
            "seed {seed}: 표가 모이지 않았다"
        );
    }
    for s in &all {
        assert_rectangular(&s.core);
    }
}

#[test]
fn table_fuzz_two_sites() {
    for seed in 0..60 {
        fuzz(seed, 2, 80);
    }
}

#[test]
fn table_fuzz_three_sites() {
    for seed in 100..130 {
        fuzz(seed, 3, 100);
    }
}
