use super::*;
use crate::collab::state::Counter;
use craft_collab_ot::client::{Entry, SyncClient};
use craft_collab_ot::sim::Rng;

/// 모든 쪽이 똑같이 만든 시작 문서: 두 문단, 각주 둘, 굵게. 각주는 나누기·합치기·지우기로 문단
/// 사이를 옮겨 다닌다.
pub(crate) fn base() -> DocumentCore {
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

pub(crate) struct Site {
    pub(crate) core: DocumentCore,
    pub(crate) st: HwpDoc,
    pub(crate) sc: SyncClient<HwpOp>,
    pub(crate) hist: crate::collab::history::History,
    ids: Counter,
    seen: usize,
}

impl Site {
    fn new(n: u64) -> Self {
        Self::with(n, base())
    }

    pub(crate) fn with(n: u64, mut core: DocumentCore) -> Self {
        let st = open_state(&mut core, &mut Counter(0)).unwrap();
        Site {
            core,
            st,
            sc: SyncClient::new(0, 0),
            hist: Default::default(),
            ids: Counter(1_000_000 * (n + 1)),
            seen: 0,
        }
    }

    pub(crate) fn capture(&mut self) -> Vec<HwpOp> {
        capture(&mut self.st, &mut self.core, &mut self.ids).unwrap()
    }

    /// 내 편집 한 단계: 뽑아 보낼 묶음에 쌓고 되돌리기 목록에 넣는다.
    pub(crate) fn edit(&mut self, f: impl FnOnce(&mut DocumentCore)) {
        f(&mut self.core);
        let (ops, inv) = capture_step(&mut self.st, &mut self.core, &mut self.ids).unwrap();
        if !ops.is_empty() {
            self.hist.push(inv, false);
            self.sc.local_edit(ops);
        }
    }

    /// 되돌리기(`redo`면 다시 하기). 한 것이 있으면 참.
    pub(crate) fn step_back(&mut self, redo: bool) -> bool {
        let r = if redo {
            self.hist.redo(&mut self.st, &mut self.core, &mut self.ids)
        } else {
            self.hist.undo(&mut self.st, &mut self.core, &mut self.ids)
        };
        match r.unwrap() {
            Some(s) => {
                self.sc.local_edit(s.ops);
                true
            }
            None => false,
        }
    }
}

/// 새 글자 모양을 만드는 서식(쪽마다 같은 번호에 다른 모양이 생긴다).
pub(crate) const CHAR_LOOKS: &[&str] = &[
    r#"{"bold":true}"#,
    r#"{"italic":true}"#,
    r#"{"italic":false}"#,
    r#"{"underline":true}"#,
    r#"{"underlineType":"Top","underlineShape":2}"#,
    r##"{"underlineColor":"#00ff00"}"##,
    r#"{"strikethrough":true,"strikeShape":3}"#,
    r##"{"strikeColor":"#0000ff"}"##,
    r#"{"subscript":true}"#,
    r#"{"superscript":true}"#,
    r#"{"emboss":true}"#,
    r#"{"engrave":true}"#,
    r#"{"kerning":true}"#,
    r#"{"outlineType":1}"#,
    r#"{"shadowType":1,"shadowOffsetX":5,"shadowOffsetY":-5}"#,
    r##"{"shadowColor":"#888888"}"##,
    r##"{"shadeColor":"#ffff00"}"##,
    r#"{"emphasisDot":2}"#,
    r#"{"fontSize":1500}"#,
    r##"{"textColor":"#ff0000"}"##,
    r#"{"fontId":1}"#,
    r#"{"ratios":[80,80,80,80,80,80,80]}"#,
    r#"{"spacings":[-5,-5,-5,-5,-5,-5,-5]}"#,
    r#"{"relativeSizes":[90,90,90,90,90,90,90]}"#,
    r#"{"charOffsets":[3,3,3,3,3,3,3]}"#,
];
/// 새 문단 모양을 만드는 서식.
const PARA_LOOKS: &[&str] = &[
    r#"{"alignment":"center"}"#,
    r#"{"alignment":"right"}"#,
    r#"{"alignment":"split"}"#,
    r#"{"indent":600}"#,
    r#"{"marginLeft":1000,"marginRight":500}"#,
    r#"{"spacingBefore":300,"spacingAfter":200}"#,
    r#"{"lineSpacing":200}"#,
    r#"{"lineSpacingType":"Fixed","lineSpacing":1300}"#,
    r#"{"lineSpacingType":"SpaceOnly","lineSpacing":400}"#,
    r#"{"lineSpacingType":"Minimum","lineSpacing":300}"#,
    r#"{"keepWithNext":true,"keepLines":true}"#,
    r#"{"pageBreakBefore":true,"widowOrphan":true}"#,
    r#"{"fontLineHeight":true,"singleLine":true}"#,
    r#"{"autoSpaceKrEn":true,"autoSpaceKrNum":true}"#,
    r#"{"englishBreakUnit":1,"koreanBreakUnit":1}"#,
    r#"{"verticalAlign":2}"#,
    r#"{"borderConnect":true,"borderIgnoreMargin":true}"#,
    r#"{"paraLevel":2}"#,
    r#"{"headType":"Outline","paraLevel":1}"#,
    r#"{"tabAutoLeft":true,"tabAutoRight":true}"#,
];

/// 문단 하나를 마구 고친다(본문 글·문단 나누기/합치기·글자/문단 모양).
pub(crate) fn random_edit(core: &mut DocumentCore, rng: &mut Rng) {
    const BITS: [&str; 6] = ["a", "가", "😀", "\t", " ", "xyz"];
    let paras = &core.document.sections[0].paragraphs;
    let pi = rng.below(paras.len());
    let len = paras[pi].text.chars().count();
    let off = rng.below(len + 1);
    let _ = match rng.below(8) {
        6 if len > off => {
            let end = off + 1 + rng.below(len - off);
            let look = CHAR_LOOKS[rng.below(CHAR_LOOKS.len())];
            core.apply_char_format_native(0, pi, off, end, look)
        }
        7 => core.apply_para_format_native(0, pi, PARA_LOOKS[rng.below(PARA_LOOKS.len())]),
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

/// 받은 뒤 저장본 맞춤으로 생길 수 있는 속성: 표 개체, 칸 폭과 그 폭을 담은 꼬리 바이트, 그리고
/// 동시 지우기로 span이 잘린 칸의 폭이 바뀔 때 함께 적는 span·높이.
fn settle_fixup(key: &str) -> bool {
    (key.starts_with("t:") && key.ends_with(":obj"))
        || (key.starts_with("c:")
            && [":w", ":h", ":span", ":extra"]
                .iter()
                .any(|s| key.ends_with(s)))
}

/// 문서가 담지 못하는 누름틀 범위 상태(끝 글자 뒤 개체가 범위 안 등)를 문서 모습으로 고치는 맞춤:
/// 원자는 그대로 두고 범위 속성만 바꾼다.
fn range_fixup(d: &craft_collab_ot::text::Delta) -> bool {
    use crate::collab::story::{K_FIELD, K_LINK_FMT};
    use craft_collab_ot::text::Op;
    d.ops().iter().all(|op| match op {
        Op::Retain { attrs, .. } => attrs
            .iter()
            .flat_map(|a| a.keys())
            .all(|k| k == K_FIELD || k == K_LINK_FMT),
        _ => false,
    })
}

/// 겹친 필드 id·메모 번호를 다시 매긴 누름틀·메모 개체 값.
fn field_fixup(st: &HwpDoc, key: &str) -> bool {
    let Some(id) = key.strip_prefix("o:").and_then(|n| n.parse::<u64>().ok()) else {
        return false;
    };
    st.text
        .0
        .values()
        .any(|d| crate::collab::story::obj_kinds(d).contains(&(id, "field".to_string())))
}

pub(crate) struct Server {
    pub(crate) log: Vec<(usize, Entry<HwpOp>)>,
}

impl Server {
    pub(crate) fn send(&mut self, from: usize, s: &mut Site) {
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

    pub(crate) fn deliver(&self, to: usize, s: &mut Site) -> bool {
        let Some((from, e)) = self.log.get(s.seen) else {
            return false;
        };
        // 받기 전 문서는 상태와 같아야 한다(편집마다 곧바로 뽑는다).
        let pre = s.capture();
        assert!(pre.is_empty(), "받기 전 문서가 상태와 다르다: {pre:?}");
        let e = Entry {
            own: *from == to,
            ..e.clone()
        };
        let r = s.sc.receive(&e).unwrap();
        apply_remote(&mut s.st, &mut s.core, &r.local)
            .unwrap_or_else(|err| panic!("rev {} 반영: {err}", e.rev));
        s.hist.rebase(&r.local);
        // 반영 뒤 문서는 상태와 같다. 다만 동시 구조 편집(행·열·합치기)이 만난 표는 저장본 모습으로
        // 맞출 것(넘친 높이, 다시 열 때 고칠 칸 폭)이 생길 수 있어, 그 맞춤만은 내 편집으로 보낸다.
        // 문서가 담지 못하는 누름틀 범위 속성, 동시에 만들어 겹친 필드 id·메모 번호도 같다.
        // 모든 쪽이 같은 상태에서 같은 계산을 하니 같은 값으로 모인다.
        let again = s.capture();
        assert!(
            again
                .iter()
                .all(|op| match op {
                    HwpOp::Reg(r) => settle_fixup(&r.key) || field_fixup(&s.st, &r.key),
                    HwpOp::Text(t) => range_fixup(&t.delta),
                    _ => false,
                }),
            "반영 뒤 문서가 상태와 다르다: {again:?}"
        );
        if !again.is_empty() {
            s.hist.rebase(&again);
            s.sc.local_edit(again);
        }
        s.seen += 1;
        true
    }
}

fn run(seed: u64, sites: usize, steps: usize) {
    let all = run_sites(seed, sites, steps, base, random_edit);
    let first = all[0].st.canon();
    for s in &all[1..] {
        assert_eq!(s.st.canon(), first, "seed {seed}: 상태가 모이지 않았다");
        assert_eq!(
            shape(&s.core),
            shape(&all[0].core),
            "seed {seed}: 문서 글이 모이지 않았다"
        );
        // 서식 번호는 쪽마다 달라도 글자·문단마다 해석된 모양 내용은 같아야 한다.
        assert_eq!(
            looks(&s.core),
            looks(&all[0].core),
            "seed {seed}: 모양 내용이 갈렸다"
        );
    }
}

/// 사이트 `sites`개가 같은 `base` 문서에서 `edit`로 고치고 주고받다가 다 보내고 다 받는다. 끝에 상태가
/// 같은지, 저장본이 상태와 같은지 본다.
pub(crate) fn run_sites(
    seed: u64,
    sites: usize,
    steps: usize,
    base: fn() -> DocumentCore,
    edit: fn(&mut DocumentCore, &mut Rng),
) -> Vec<Site> {
    let mut rng = Rng::new(seed);
    let mut all: Vec<Site> = (0..sites as u64).map(|n| Site::with(n, base())).collect();
    let mut server = Server { log: Vec::new() };
    for _ in 0..steps {
        let c = rng.below(sites);
        match rng.below(10) {
            0..=4 => {
                edit(&mut all[c].core, &mut rng);
                let ops = all[c].capture();
                all[c].sc.local_edit(ops);
            }
            5 | 6 => server.send(c, &mut all[c]),
            _ => {
                server.deliver(c, &mut all[c]);
            }
        }
    }
    // 다 보내고 다 받는다. 맞춤이 서로 주고받으며 끝나지 않으면 실패다.
    for round in 0.. {
        assert!(round < 20, "seed {seed}: 맞춤이 끝나지 않는다");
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
    }
    for s in &mut all {
        exported_matches_state(s, seed);
    }
    all
}

/// 반영한 문서를 HWP로 저장해 다시 열어도 상태와 같다(동기화 자료는 파일에 없다).
pub(crate) fn exported_matches_state(s: &mut Site, seed: u64) {
    let bytes = s
        .core
        .export_hwp_native()
        .unwrap_or_else(|e| panic!("seed {seed}: 저장 {e}"));
    let mut again =
        DocumentCore::from_bytes(&bytes).unwrap_or_else(|e| panic!("seed {seed}: 다시 열기 {e}"));
    let mut st = s.st.clone();
    let ops = capture(&mut st, &mut again, &mut Counter(9_000_000_000)).unwrap();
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
    apply_remote(&mut a.st, &mut a.core, &ops).unwrap();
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
    apply_remote(&mut a.st, &mut a.core, &ops).unwrap();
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
    apply_remote(&mut a.st, &mut a.core, &ops).unwrap();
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

/// 문단마다 (글자마다 해석된 글자 모양, 문단 모양). 번호가 아니라 내용으로 견준다.
fn looks(core: &DocumentCore) -> Vec<(Vec<Value>, Value)> {
    // 내용 열쇠의 값(다른 표 참조도 열쇠로 바뀐 것)으로 비교한다: 번호는 쪽마다 달라도 된다.
    let keys = Keys::new(&core.document);
    let val = |t, i: usize| keys.entry(t, i).map(|e| e.1).unwrap_or(Value::Null);
    core.document.sections[0]
        .paragraphs
        .iter()
        .map(|p| {
            let n = p.text.chars().count();
            let cs = (0..=n)
                .map(|i| val(Tbl::Char, p.char_shape_id_at(i).unwrap_or(0) as usize))
                .collect();
            (cs, val(Tbl::Para, p.para_shape_id as usize))
        })
        .collect()
}

/// 서식 옵션마다: 다른 쪽에 같은 모양으로 가고, 저장했다 다시 열어도 열쇠가 같다(저장할 때 다시 짜는
/// 필드가 열쇠에 섞이지 않는다).
#[test]
fn every_format_option_travels_and_survives_saving() {
    for (i, look) in CHAR_LOOKS.iter().chain(PARA_LOOKS).enumerate() {
        let mut all = [Site::new(0), Site::new(1)];
        let mut server = Server { log: Vec::new() };
        let r = if i < CHAR_LOOKS.len() {
            all[0].core.apply_char_format_native(0, 0, 0, 2, look)
        } else {
            all[0].core.apply_para_format_native(0, 0, look)
        };
        r.unwrap_or_else(|e| panic!("{look}: {e:?}"));
        let ops = all[0].capture();
        all[0].sc.local_edit(ops);
        server.send(0, &mut all[0]);
        for (c, s) in all.iter_mut().enumerate() {
            while server.deliver(c, s) {}
        }
        assert_eq!(looks(&all[0].core), looks(&all[1].core), "{look}");
        for s in &mut all {
            exported_matches_state(s, i as u64);
        }
    }
}

/// 두 쪽이 동시에 새 글자 모양을 만들면 둘 다 같은 번호에 생긴다. 내용 열쇠로 실어야 서로의 모양이
/// 제 모양으로 보인다.
#[test]
fn new_shapes_made_at_once_both_survive() {
    let mut all = [Site::new(0), Site::new(1)];
    let mut server = Server { log: Vec::new() };
    all[0]
        .core
        .apply_char_format_native(0, 0, 0, 2, r#"{"italic":true}"#)
        .unwrap();
    all[1]
        .core
        .apply_char_format_native(0, 1, 0, 2, r#"{"underline":true}"#)
        .unwrap();
    for (c, s) in all.iter_mut().enumerate() {
        let ops = s.capture();
        s.sc.local_edit(ops);
        server.send(c, s);
    }
    for (c, s) in all.iter_mut().enumerate() {
        while server.deliver(c, s) {}
    }
    assert_eq!(all[0].st.canon(), all[1].st.canon());
    assert_eq!(
        looks(&all[0].core),
        looks(&all[1].core),
        "모양 내용이 갈렸다"
    );
    let l = looks(&all[0].core);
    assert!(l[0].0[0]["italic"] == true && l[0].0[0]["underline_type"] == "None");
    assert!(l[1].0[0]["italic"] == false && l[1].0[0]["underline_type"] != "None");
}
