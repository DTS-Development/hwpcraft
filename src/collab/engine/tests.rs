use super::*;
use crate::collab::state::Counter;
use crate::collab::story::RawIds;
use craft_collab_ot::client::{Entry, SyncClient};
use craft_collab_ot::sim::Rng;

/// 모든 쪽이 똑같이 만든 시작 문서: 두 문단, 각주 둘, 굵게 모양이 이미 서식표에 있다(서식 번호가
/// 쪽마다 같게 — 내용 열쇠는 다음 단계). 각주는 나누기·합치기·지우기로 문단 사이를 옮겨 다닌다.
fn base() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "가나다 abc 😀끝").unwrap();
    core.apply_char_format_native(0, 0, 1, 3, r#"{"bold":true}"#)
        .unwrap();
    core.insert_footnote_native(0, 0, 2).unwrap();
    core.insert_footnote_native(0, 0, 8).unwrap();
    core.split_paragraph_native(0, 0, 5, None).unwrap();
    core
}

fn char_shapes(core: &DocumentCore) -> String {
    format!("{:?}", core.document.doc_info.char_shapes)
}

/// 문단마다 (글, 각주 수).
fn shape(core: &DocumentCore) -> Vec<(String, usize)> {
    core.document.sections[0]
        .paragraphs
        .iter()
        .map(|p| {
            (
                p.text.clone(),
                p.controls
                    .iter()
                    .filter(|c| matches!(c, Control::Footnote(_)))
                    .count(),
            )
        })
        .collect()
}

struct Site {
    core: DocumentCore,
    st: HwpDoc,
    sc: SyncClient<HwpOp>,
    ids: Counter,
    seen: usize,
}

impl Site {
    fn new(n: u64) -> Self {
        let core = base();
        let st = open_state(&core, &RawIds, &mut Counter(0)).unwrap();
        Site {
            core,
            st,
            sc: SyncClient::new(0, 0),
            ids: Counter(1_000_000 * (n + 1)),
            seen: 0,
        }
    }

    fn capture(&mut self) -> Vec<HwpOp> {
        capture(&mut self.st, &self.core, &RawIds, &mut self.ids).unwrap()
    }
}

/// 문단 하나를 마구 고친다(본문 글·문단 나누기/합치기·굵게).
fn random_edit(core: &mut DocumentCore, rng: &mut Rng) {
    const BITS: [&str; 6] = ["a", "가", "😀", "\t", " ", "xyz"];
    let paras = &core.document.sections[0].paragraphs;
    let pi = rng.below(paras.len());
    let len = paras[pi].text.chars().count();
    let off = rng.below(len + 1);
    let _ = match rng.below(6) {
        0 | 1 => core.insert_text_native(0, pi, off, BITS[rng.below(BITS.len())]),
        2 if len > off => {
            let n = 1 + rng.below((len - off).min(3));
            core.delete_text_native(0, pi, off, n)
        }
        3 => core.split_paragraph_native(0, pi, off, None),
        4 if pi > 0 => core.merge_paragraph_native(0, pi),
        4 if pi + 1 < paras.len() => {
            let end = rng.below(paras[pi + 1].text.chars().count() + 1);
            core.delete_range_native(0, pi, off, pi + 1, end, None)
        }
        5 if len > off => {
            let end = off + 1 + rng.below(len - off);
            let bold = if rng.chance(1, 2) { "true" } else { "false" };
            core.apply_char_format_native(0, pi, off, end, &format!(r#"{{"bold":{bold}}}"#))
        }
        _ => Ok(String::new()),
    };
}

struct Server {
    log: Vec<(usize, Entry<HwpOp>)>,
}

impl Server {
    fn send(&mut self, from: usize, s: &mut Site) {
        if let Some(b) = s.sc.next_send() {
            let rev = self.log.len() as u64 + 1;
            self.log.push((
                from,
                Entry {
                    rev,
                    base: b.base,
                    own: false,
                    ops: b.ops,
                },
            ));
        }
    }

    fn deliver(&self, to: usize, s: &mut Site) -> bool {
        let Some((from, e)) = self.log.get(s.seen) else {
            return false;
        };
        // 받기 전 문서는 상태와 같아야 한다(편집마다 곧바로 뽑는다).
        assert!(s.capture().is_empty(), "받기 전 문서가 상태와 다르다");
        let e = Entry {
            own: *from == to,
            ..e.clone()
        };
        let r = s.sc.receive(&e).unwrap();
        apply_remote(&mut s.st, &mut s.core, &r.local, &RawIds)
            .unwrap_or_else(|err| panic!("rev {} 반영: {err}", e.rev));
        let again = s.capture();
        assert!(again.is_empty(), "반영 뒤 문서가 상태와 다르다: {again:?}");
        s.seen += 1;
        true
    }
}

fn run(seed: u64, sites: usize, steps: usize) {
    let mut rng = Rng::new(seed);
    let mut all: Vec<Site> = (0..sites as u64).map(Site::new).collect();
    let mut server = Server { log: Vec::new() };
    for _ in 0..steps {
        let c = rng.below(sites);
        match rng.below(10) {
            0..=4 => {
                random_edit(&mut all[c].core, &mut rng);
                let ops = all[c].capture();
                all[c].sc.local_edit(ops);
            }
            5 | 6 => server.send(c, &mut all[c]),
            _ => {
                server.deliver(c, &mut all[c]);
            }
        }
    }
    // 다 보내고 다 받는다.
    loop {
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
    for s in &all[1..] {
        assert_eq!(s.st.canon(), first, "seed {seed}: 상태가 모이지 않았다");
        assert_eq!(
            shape(&s.core),
            shape(&all[0].core),
            "seed {seed}: 문서 글이 모이지 않았다"
        );
        // 서식 번호를 그대로 싣는 동안은 서식표가 쪽마다 같아야 한다(어긋나면 조용히 다른 모양이 된다).
        assert_eq!(
            char_shapes(&s.core),
            char_shapes(&all[0].core),
            "seed {seed}: 서식표가 갈라졌다"
        );
    }
    for s in &mut all {
        exported_matches_state(s, seed);
    }
}

/// 반영한 문서를 HWP로 저장해 다시 열어도 상태와 같다(동기화 자료는 파일에 없다).
fn exported_matches_state(s: &mut Site, seed: u64) {
    let bytes = s
        .core
        .export_hwp_native()
        .unwrap_or_else(|e| panic!("seed {seed}: 저장 {e}"));
    let again =
        DocumentCore::from_bytes(&bytes).unwrap_or_else(|e| panic!("seed {seed}: 다시 열기 {e}"));
    let mut st = s.st.clone();
    let ops = capture(&mut st, &again, &RawIds, &mut Counter(9_000_000_000)).unwrap();
    assert!(
        ops.is_empty(),
        "seed {seed}: 저장본이 상태와 다르다 {ops:?}"
    );
    assert!(
        !String::from_utf8_lossy(&bytes).contains("\"o\":"),
        "seed {seed}: 저장본에 동기화 자료"
    );
}

#[test]
fn open_state_is_deterministic_and_capture_starts_empty() {
    let mut a = Site::new(0);
    let b = Site::new(1);
    assert_eq!(a.st, b.st);
    assert!(a.capture().is_empty());
}

#[test]
fn a_remote_edit_lands_in_the_other_document() {
    let mut a = Site::new(0);
    let mut b = Site::new(1);
    b.core.insert_text_native(0, 1, 2, "새 글").unwrap();
    b.core.split_paragraph_native(0, 0, 2, None).unwrap();
    b.core
        .apply_char_format_native(0, 2, 0, 2, r#"{"bold":true}"#)
        .unwrap();
    let ops = b.capture();
    assert!(!ops.is_empty());
    apply_remote(&mut a.st, &mut a.core, &ops, &RawIds).unwrap();
    assert_eq!(shape(&a.core), shape(&b.core));
    assert!(
        a.capture().is_empty(),
        "반영한 문서를 다시 투영하면 상태와 같다"
    );
    let sa = &a.core.document.sections[0].paragraphs[2];
    let sb = &b.core.document.sections[0].paragraphs[2];
    assert_eq!(sa.char_shape_id_at(0), sb.char_shape_id_at(0));
}

#[test]
fn deleting_everything_keeps_the_section_paragraph() {
    let mut a = Site::new(0);
    let mut b = Site::new(1);
    b.core.merge_paragraph_native(0, 1).unwrap();
    let n = b.core.document.sections[0].paragraphs[0]
        .text
        .chars()
        .count();
    b.core.delete_text_native(0, 0, 0, n).unwrap();
    let ops = b.capture();
    apply_remote(&mut a.st, &mut a.core, &ops, &RawIds).unwrap();
    assert_eq!(shape(&a.core), shape(&b.core));
    assert!(a.core.document.sections[0].paragraphs[0]
        .controls
        .iter()
        .any(|c| matches!(c, Control::SectionDef(_))));
    assert!(a.capture().is_empty());
}

#[test]
fn a_footnote_moves_with_a_remote_split_and_keeps_its_place() {
    let mut a = Site::new(0);
    let mut b = Site::new(1);
    // 첫 문단 "가나[각주]다 a"를 각주 앞에서 나눈다 → 각주가 새 문단으로 옮겨 간다.
    b.core.split_paragraph_native(0, 0, 1, None).unwrap();
    b.core.insert_text_native(0, 1, 1, "끼").unwrap();
    let ops = b.capture();
    apply_remote(&mut a.st, &mut a.core, &ops, &RawIds).unwrap();
    assert_eq!(shape(&a.core), shape(&b.core));
    assert!(a.capture().is_empty());
    let (pa, pb) = (
        &a.core.document.sections[0].paragraphs[1],
        &b.core.document.sections[0].paragraphs[1],
    );
    assert_eq!(pa.control_text_positions(), pb.control_text_positions());
}

#[test]
fn op_wire_round_trips() {
    let mut b = Site::new(1);
    b.core.insert_text_native(0, 0, 0, "x").unwrap();
    let ops = b.capture();
    let s = serde_json::to_string(&ops).unwrap();
    assert!(s.contains(r#""t":"text""#), "{s}");
    let back: Vec<HwpOp> = serde_json::from_str(&s).unwrap();
    assert_eq!(back, ops);
}

#[test]
fn two_sites_converge_under_random_edits() {
    for seed in 1..=40 {
        run(seed, 2, 120);
    }
}

#[test]
fn three_sites_converge_under_random_edits() {
    for seed in 100..=120 {
        run(seed, 3, 150);
    }
}
