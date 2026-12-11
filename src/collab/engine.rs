//! 문서 <-> 동시 편집 상태: 처음 상태 만들기, 내 편집을 op로 뽑기(상태와 문서의 차분), 원격 op 반영.
//!
//! 구역 본문 스토리(`s:<구역 id>`), 서식표(내용 열쇠 `k:`·스타일 `sty:`), 표 속(`table`), 표 밖 개체
//! 값(`o:`)과 개체 안 문단 그릇 스토리(`x:<개체>:<그릇>`), 구역 정보(`sec:`)를 다룬다.

use craft_collab_ot::core::{Doc, Invert};
use craft_collab_ot::reg::RegOp;
use craft_collab_ot::seq::SeqOp;
use craft_collab_ot::text::{Delta, Insert, Op};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

use super::hidden::op_key;
use super::memo::BodyMemo;
use super::formats::{ensure_key, intern, sync_styles, KeyMemo, Keys, Tbl, STY_PREFIX};
use super::object::{
    containers, ensure_bin, from_value, inner_key, inner_owner, keep_inner, obj_value, story_bins,
};
use super::reconcile::{reconcile, Changed};
use super::section::{put_section, sec_of, sec_props, sec_reg, sec_refs, sec_values};
use super::state::{text_op, HwpDoc, HwpOp, IdGen, KeyedSeq};
use super::story::{obj_ids, obj_kinds, obj_order, paras_to_delta, K_CHAR, K_PARA};
use super::table::{
    capture_tables, cell_key, cell_story, check_nest, check_size, obj_keys, table_keys, table_of, Layout, Project,
};
use crate::document_core::DocumentCore;
use crate::model::control::Control;
use crate::model::document::Document;
use crate::model::paragraph::Paragraph;
use crate::model::table::Table;

/// 구역 목록 키.
pub const SECS: &str = "secs";

pub fn body_key(sec_id: u64) -> String {
    format!("s:{sec_id}")
}

/// 문서의 처음 상태. 구역·개체 id는 `ids`에서 문서 순서로 받는다(같은 문서·같은 `ids`면 어느 쪽이 열어도 같다).
/// 열기 전에 문서를 저장본 모습으로 맞춘다(칸 폭 복구·넘친 표 높이, 다시 열 때와 같은 계산).
/// 서식표 항목 중 상태에 없는 것의 `k:` set을 `out`에 쌓는다(쓰이지 않는 것까지). 열 때와 잡을 때 모두 부른다:
/// 잡을 때 빠뜨리면 저장본 서식표에만 있는 항목이 늦게 온 사람의 상태에만 생기고, 그 사람이 그 서식을 쓸 때
/// `k:`를 보내지 않아 남이 resync한다.
/// `seen`(지난번 끝까지 살핀 항목 수) 뒤의 항목만 보고, 이번에 살핀 수를 돌려준다. 서식표 항목은 지우지 않고
/// 상태의 `k:`도 지우지 않으니(`kept_key`) 앞 항목은 다시 볼 필요가 없다. 어느 표가 줄었으면 처음부터 본다.
fn info_sets(
    st: &HwpDoc,
    info: &crate::model::document::DocInfo,
    keys: &Keys,
    out: &mut Vec<(String, Value)>,
    seen: &InfoSeen,
) -> Result<InfoSeen, String> {
    let mut tables = vec![Tbl::Border, Tbl::Tab, Tbl::Char, Tbl::Numbering, Tbl::Bullet, Tbl::Para];
    tables.extend((0..info.font_faces.len()).map(Tbl::Font));
    let counts: Vec<usize> = tables
        .iter()
        .map(|t| match *t {
            Tbl::Font(s) => info.font_faces[s].len(),
            Tbl::Border => info.border_fills.len(),
            Tbl::Tab => info.tab_defs.len(),
            Tbl::Char => info.char_shapes.len(),
            Tbl::Numbering => info.numberings.len(),
            Tbl::Bullet => info.bullets.len(),
            Tbl::Para => info.para_shapes.len(),
        })
        .collect();
    let shrank = seen.counts.iter().zip(&counts).any(|(s, n)| s > n);
    for (idx, (&t, &n)) in tables.iter().zip(&counts).enumerate() {
        let from = if shrank { 0 } else { seen.counts.get(idx).copied().unwrap_or(0) };
        #[cfg(test)]
        INFO_KEYED.with(|c| c.set(c.get() + n.saturating_sub(from)));
        for i in from..n {
            if let Some(k) = keys.key(t, i) {
                ensure_key(&st.reg, keys, &k, out)?;
            }
        }
    }
    Ok(InfoSeen { counts, body: BodyMemo::default() })
}

#[cfg(test)]
thread_local! {
    /// 잡기가 열쇠를 만든 서식표 항목 수(시험용).
    pub(crate) static INFO_KEYED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 잡기가 지난번에 본 것: 서식표마다 이미 살핀 항목 수([`info_sets`] 차례, W2)와 본문 문단 투영 기억([`BodyMemo`],
/// 결정 21). 세션이 들고 다니며 키마다 새 항목·바뀐 문단만 본다. 상태를 갈아 끼우거나 `k:`를 지운 뒤, 되돌리기
/// 뒤에는 기본값(처음부터)으로 되돌린다.
#[derive(Clone, Debug, Default)]
pub struct InfoSeen {
    counts: Vec<usize>,
    body: BodyMemo,
}

pub fn open_state(core: &mut DocumentCore, ids: &mut dyn IdGen) -> Result<HwpDoc, String> {
    core.settle_stored_cell_frame_widths();
    core.settle_grown_table_heights();
    let core = &*core;
    let mut st = HwpDoc::default();
    let keys = Keys::new(&core.document);
    let fmt = &keys;
    for (i, sec) in core.document.sections.iter().enumerate() {
        let sid = ids.next_id().ok_or("id가 모자란다")?;
        st.apply(&HwpOp::Seq(KeyedSeq {
            key: SECS.into(),
            op: SeqOp::Ins {
                i,
                id: sid,
                v: json!({}),
            },
        }))
        .map_err(|e| e.to_string())?;
        let mut short = false;
        let d = paras_to_delta(&sec.paragraphs, fmt, &mut |_, _, _| {
            ids.next_id().unwrap_or_else(|| {
                short = true;
                0
            })
        });
        if short {
            return Err("id가 모자란다".into());
        }
        st.apply(&text_op(&body_key(sid), d))
            .map_err(|e| e.to_string())?;
    }
    // 서식표 항목은 쓰이지 않는 것까지 모두 싣는다: 나중에 들어온 사람도 같은 파일에서 같은 열쇠를
    // 얻고, 옛 모양을 되살리는 op(되돌리기)도 받는 쪽에서 풀 수 있다.
    let mut sets = Vec::new();
    info_sets(&st, &core.document.doc_info, &keys, &mut sets, &InfoSeen::default())?;
    style_sets(&st, &keys, &mut sets)?;
    for (sec, sid) in core.document.sections.iter().zip(st.seq_ids(SECS)) {
        section_sets(&st, sec, sid, &keys, &mut sets)?;
    }
    for (k, v) in sets {
        st.apply(&HwpOp::Reg(RegOp::set(k, v)))
            .map_err(|e| e.to_string())?;
    }
    // 표 속은 본문 개체 id 다음에 문서 순서로 id를 받는다.
    let mut inner = Vec::new();
    let mut sets = Vec::new();
    for (sec, sid) in core.document.sections.iter().zip(st.seq_ids(SECS)) {
        let story = st.story(&body_key(sid));
        capture_tables(
            &st,
            &sec.paragraphs,
            &story,
            &keys,
            ids,
            &mut sets,
            &mut inner,
        )?;
    }
    if !sets.is_empty() {
        return Err(format!("열지 않은 서식 열쇠 {}", sets[0].0));
    }
    for op in &inner {
        st.apply(op).map_err(|e| e.to_string())?;
    }
    Ok(st)
}

/// 문서 스타일 중 상태와 다른 것의 `sty:` set(과 그 모양 열쇠)을 `out`에 쌓는다. 스타일을 지우는 일은
/// 싣지 않는다(문단이 가리키는 이름이 사라지지 않게).
fn style_sets(st: &HwpDoc, keys: &Keys, out: &mut Vec<(String, Value)>) -> Result<(), String> {
    for (i, name) in keys.style_names().into_iter().enumerate() {
        let v = keys.style_value(i);
        let rk = format!("{STY_PREFIX}{name}");
        if st.reg.0.get(&rk) == Some(&v) {
            continue;
        }
        for f in ["para_shape_id", "char_shape_id"] {
            if let Some(k) = v.get(f).and_then(Value::as_str) {
                ensure_key(&st.reg, keys, k, out)?;
            }
        }
        out.push((rk, v));
    }
    Ok(())
}

/// 스토리 변경이 쓰는 서식 열쇠(글자·문단 모양).
pub(super) fn used_keys(d: &Delta) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for op in d.ops() {
        let attrs = match op {
            Op::Insert { attrs, .. } | Op::Retain { attrs, .. } => attrs.as_ref(),
            _ => None,
        };
        for a in attrs.into_iter() {
            for k in [K_CHAR, K_PARA] {
                if let Some(Value::String(s)) = a.get(k) {
                    out.insert(s.clone());
                }
            }
        }
    }
    out
}

/// 개체 id를 지운(`{"o":0,"k":종류}`) 스토리. 차분은 이 꼴끼리 내고, 새로 생긴 개체에만 id를 준다.
pub(super) fn erase_ids(d: &Delta) -> Delta {
    let mut out = Delta::new();
    for op in d.ops() {
        match op {
            Op::Insert {
                ins: Insert::Embed(v),
                attrs,
            } if v.get("o").is_some() => {
                let mut v = v.clone();
                v["o"] = json!(0);
                out.push(Op::Insert {
                    ins: Insert::Embed(v),
                    attrs: attrs.clone(),
                })
            }
            _ => out.push(op.clone()),
        }
    }
    out
}

/// 차분의 새 개체(`{"o":0}`)에 id를 준다.
fn assign_ids(d: &Delta, ids: &mut dyn IdGen) -> Result<Delta, String> {
    let mut out = Delta::new();
    for op in d.ops() {
        match op {
            Op::Insert {
                ins: Insert::Embed(v),
                attrs,
            } if v.get("o") == Some(&Value::from(0)) => {
                let mut v = v.clone();
                v["o"] = json!(ids.next_id().ok_or("id가 모자란다")?);
                out.push(Op::Insert {
                    ins: Insert::Embed(v),
                    attrs: attrs.clone(),
                })
            }
            _ => out.push(op.clone()),
        }
    }
    Ok(out)
}

/// 스토리 마지막 원자(문단 끝)를 떼어 낸다: (앞부분, 마지막 문단 끝만 든 delta).
fn split_final_end(d: &Delta) -> Option<(Delta, Delta)> {
    let n = d.target_len();
    let last = d.slice(n.checked_sub(craft_collab_ot::text::EMBED_LEN)?, n);
    match last.ops() {
        [Op::Insert {
            ins: Insert::Embed(v),
            ..
        }] if v.get("p").is_some() => {
            Some((d.slice(0, n - craft_collab_ot::text::EMBED_LEN), last))
        }
        _ => None,
    }
}

/// 상태 스토리를 문서 투영으로 바꾸는 변경. 마지막 문단 끝은 늘 마지막에 남긴다(지우지도 그 뒤에
/// 넣지도 않고 속성만 바꾼다). 모든 쪽의 op가 이렇게 생기면 변환 뒤에도 스토리는 문단 끝으로 끝난다.
fn story_change(old: &Delta, now: &Delta) -> Delta {
    let ((old_body, old_end), (now_body, now_end)) =
        match (split_final_end(old), split_final_end(now)) {
            (Some(o), Some(n)) => (o, n),
            _ => return old.diff(now),
        };
    let mut change = old_body.diff(&now_body);
    let end_change = old_end.diff(&now_end);
    if !end_change.is_empty() {
        let rest = old_body.target_len() - change.base_len();
        if rest > 0 {
            change = change.retain(rest, None);
        }
        for op in end_change.ops() {
            change.push(op.clone());
        }
    }
    change
}

/// [`story_change`]를 앞뒤 같은 op를 걷어낸 가운데에만 한다(키 하나에 문서 전체를 글자 단위로 비교하지 않게).
/// 마지막 문단 끝이 같으면 뒤에 남으니 가운데는 그냥 차분, 다르면 가운데에 마지막 문단 끝이 있어 `story_change`.
fn trimmed_change(old: &Delta, now: &Delta) -> Delta {
    let (a, b) = (old.ops(), now.ops());
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let mid = |ops: &[Op]| Delta::from_ops(ops[pre..ops.len() - suf].to_vec());
    let (om, nm) = (mid(a), mid(b));
    let inner = if suf > 0 { om.diff(&nm) } else { story_change(&om, &nm) };
    let lead: usize = a[..pre].iter().map(Op::len).sum();
    let mut change = Delta::new();
    if lead > 0 {
        change.push(Op::Retain { n: lead, attrs: None });
    }
    for op in inner.ops() {
        change.push(op.clone());
    }
    let change = change.chop();
    debug_assert_eq!(old.compose(&change), *now, "앞뒤를 걷은 차분이 문서에 닿지 않는다");
    change
}

/// 스토리 하나: 상태 `old`와 문서 문단의 차이(새 개체에 id를 준 것, 없으면 `None`)와 바뀐 뒤 스토리.
pub(super) fn story_diff(
    old: &Delta,
    paras: &[Paragraph],
    keys: &Keys,
    ids: &mut dyn IdGen,
) -> Result<(Option<Delta>, Delta), String> {
    let now = paras_to_delta(paras, keys, &mut |_, _, _| 0);
    Ok(match diff_to(old, &now, ids)? {
        Some((change, new)) => (Some(change), new),
        None => (None, old.clone()),
    })
}

/// 상태 스토리 `old`에서 투영 `now`(개체 id 0)로 가는 변경(새 개체에 id를 준 것)과 바뀐 뒤 스토리. 같으면 `None`.
fn diff_to(old: &Delta, now: &Delta, ids: &mut dyn IdGen) -> Result<Option<(Delta, Delta)>, String> {
    let change = trimmed_change(&erase_ids(old), now);
    if change
        .ops()
        .iter()
        .all(|op| matches!(op, Op::Retain { attrs: None, .. }))
    {
        return Ok(None);
    }
    let change = assign_ids(&change, ids)?;
    let new = old.compose_checked(&change)?;
    Ok(Some((change, new)))
}

/// 문서가 상태에서 달라진 만큼을 op로 뽑아 상태에 적용하고 돌려준다(바뀐 게 없으면 빈 목록).
pub fn capture(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ids: &mut dyn IdGen,
) -> Result<Vec<HwpOp>, String> {
    capture_step(st, core, ids).map(|(ops, _)| ops)
}

/// [`capture_step`]과 같고, 서식표는 `seen` 뒤 항목만 본다. 잡기가 성공하면 `seen`을 옮긴다.
pub fn capture_step_from(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ids: &mut dyn IdGen,
    seen: &mut InfoSeen,
) -> Result<(Vec<HwpOp>, Vec<HwpOp>), String> {
    let (ops, inv, next) = capture_inner(st, core, ids, seen)?;
    *seen = next;
    Ok((ops, inv))
}

/// [`capture`]와 같고, 뽑은 편집을 되돌리는 op 열(편집 직후 상태에 적용한다)도 함께 돌려준다.
pub fn capture_step(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ids: &mut dyn IdGen,
) -> Result<(Vec<HwpOp>, Vec<HwpOp>), String> {
    capture_inner(st, core, ids, &mut InfoSeen::default()).map(|(ops, inv, _)| (ops, inv))
}

fn capture_inner(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ids: &mut dyn IdGen,
    seen: &mut InfoSeen,
) -> Result<(Vec<HwpOp>, Vec<HwpOp>, InfoSeen), String> {
    // 상태는 저장본과 같은 값을 싣는다: 저장할 때 키울 표 높이를 먼저 문서에 적는다.
    core.settle_stored_cell_frame_widths();
    core.settle_grown_table_heights();
    let core = &*core;
    let secs = st.seq_ids(SECS);
    if secs.len() != core.document.sections.len() {
        return Err("구역 수 변경은 아직 동시 편집에 싣지 못한다".into());
    }
    let keys = Keys::new(&core.document);
    // 본문 투영 기억은 꺼내 쓴다: 잡기가 실패하면 기억 없이 남아 다음 잡기가 처음부터 투영한다.
    let mut body = std::mem::take(&mut seen.body).checked(&keys);
    // 서식 열쇠·스타일 set은 그것을 쓰는 글 op보다 앞에 낸다(받는 쪽이 글을 맞출 때 값이 있어야 한다).
    let mut sets = Vec::new();
    let mut next = info_sets(st, &core.document.doc_info, &keys, &mut sets, seen)?;
    style_sets(st, &keys, &mut sets)?;
    // 표 속(행·열 목록, 칸 글·속성)은 그 표를 넣는 글 op보다 앞에 낸다.
    let mut inner = Vec::new();
    let mut texts = Vec::new();
    for (si, (sec, sid)) in core.document.sections.iter().zip(secs).enumerate() {
        let key = body_key(sid);
        let now = body.project(si, &sec.paragraphs, &keys);
        let old = st.story(&key);
        let (change, story) = match diff_to(&old, &now, ids)? {
            Some((change, new)) => (Some(change), new),
            None => (None, old),
        };
        capture_tables(
            st,
            &sec.paragraphs,
            &story,
            &keys,
            ids,
            &mut sets,
            &mut inner,
        )?;
        if let Some(change) = change {
            for k in used_keys(&change) {
                ensure_key(&st.reg, &keys, &k, &mut sets)?;
            }
            texts.push(text_op(&key, change));
        }
        section_sets(st, sec, sid, &keys, &mut sets)?;
    }
    let mut out: Vec<HwpOp> = sets
        .into_iter()
        .map(|(k, v)| HwpOp::Reg(RegOp::set(k, v)))
        .collect();
    out.extend(inner);
    out.extend(texts);
    let mut inverse = Vec::new();
    for op in &out {
        inverse.splice(0..0, undoable(op.invert(st)));
        st.apply(op).map_err(|e| e.to_string())?;
    }
    next.body = body;
    Ok((out, inverse, next))
}

/// 한 번 들어오면 남겨 두는 값: 서식 내용(`k:`)·그림 자료(`bin:`)는 내용이 곧 이름이라 되돌려 지우면 그 사이 같은
/// 내용을 쓴 남의 글이 없는 열쇠를 가리킨다. 개체 값(`o:`)은 내가 넣은 개체를 남이 지웠다가 되돌려 다시 넣을 수
/// 있다(내 넣기 되돌림이 값을 지우면 그 embed가 값 없이 돌아온다). 지운 개체의 값처럼 숨은 자료로 남는다.
pub(crate) fn kept_key(key: &str) -> bool {
    key.starts_with(super::formats::K_PREFIX) || key.starts_with("bin:") || key.starts_with("o:")
}

fn undoable(ops: Vec<HwpOp>) -> Vec<HwpOp> {
    ops.into_iter()
        .filter(|op| !matches!(op, HwpOp::Reg(r) if r.value.is_none() && kept_key(&r.key)))
        .collect()
}

/// 되돌리기·다시 하기: 이미 op 모양인 내 편집(지금 상태에 적용되는 꼴)을 상태와 문서에 반영한다.
/// 돌려주는 값: 이 편집을 되돌리는 op 열(반영 직후 상태에 적용한다).
pub fn apply_local(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ops: &[HwpOp],
) -> Result<Vec<HwpOp>, String> {
    let mut probe = st.clone();
    let mut inverse = Vec::new();
    for op in ops {
        inverse.splice(0..0, undoable(op.invert(&probe)));
        probe.apply(op).map_err(|e| e.to_string())?;
    }
    apply_remote(st, core, ops)?;
    Ok(inverse)
}

/// 구역 값 중 상태와 다른 것의 `sec:` set(과 그 값이 쓰는 서식 열쇠)을 `out`에 쌓는다.
fn section_sets(
    st: &HwpDoc,
    sec: &crate::model::document::Section,
    sid: u64,
    keys: &Keys,
    out: &mut Vec<(String, Value)>,
) -> Result<(), String> {
    for (name, v) in sec_values(sec, keys) {
        let k = sec_reg(sid, name);
        if st.reg.0.get(&k) == Some(&v) {
            continue;
        }
        let mut refs = Vec::new();
        sec_refs(name, &v, &mut refs);
        for r in refs {
            ensure_key(&st.reg, keys, &r, out)?;
        }
        out.push((k, v));
    }
    Ok(())
}

/// 원격 op(이미 내 미확정 편집 뒤로 변환된 것)를 상태와 문서에 반영한다.
///
/// 본문 글 op는 바로 문단에 맞춘다. 표 속 op(행·열 목록, 칸 글·속성, 표 속성)와 개체 그릇 글 op는 상태에만
/// 먼저 반영하고, 받기 전 배치와 글을 기억해 두었다가 끝에 바뀐 표·그릇마다 한 번 맞춘다.
pub fn apply_remote(st: &mut HwpDoc, core: &mut DocumentCore, ops: &[HwpOp]) -> Result<(), String> {
    apply_remote_keyed(st, core, ops, &mut KeyMemo::default())
}

/// [`apply_remote`]에 서식 열쇠 기억을 이어 쓴다(한 메시지의 변경들이 함께 쓴다, 결정 32). 열쇠 -> 번호 표는 서식표
/// 전체를 해시하니 변경마다 새로 셈하지 않는다. 서식표나 그림 자료를 바꿨을 수 있으면(서식·그림을 넣음, 스타일·구역·표를
/// 맞춤, 개체를 지음) 기억을 비운다.
pub(crate) fn apply_remote_keyed(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ops: &[HwpOp],
    memo: &mut KeyMemo,
) -> Result<(), String> {
    let mut touched = BTreeSet::new();
    // 칸 글 말고도 바뀐 것(행·열·칸 속성·표 속성)이 있는 표: 표 전체를 다시 흘리고 구역을 다시 조판한다.
    let mut heavy = BTreeSet::new();
    let mut old_lay = HashMap::new();
    let mut old_story = HashMap::new();
    let mut fresh = Vec::new();
    let mut made = Vec::new();
    let mut inner = BTreeSet::new();
    let mut objs = BTreeSet::new();
    let mut notes = false;
    let mut secs = BTreeSet::new();
    for op in ops {
        // 구역 목록은 잡을 때도 싣지 않는다(capture_step). 받은 것이 바꾸려 하면 문서와 어긋나니 받지 않는다.
        if op_key(op) == SECS {
            return Err("받은 변경이 구역 수를 바꾼다(아직 동시 편집에 싣지 못한다)".into());
        }
        if let HwpOp::Reg(r) = op {
            if let Some(sid) = sec_of(&r.key) {
                st.apply(op).map_err(|e| e.to_string())?;
                secs.insert(sid);
                continue;
            }
            if let Some(id) = r.key.strip_prefix("o:").and_then(|n| n.parse::<u64>().ok()) {
                objs.insert(id);
            }
            if r.key.starts_with(STY_PREFIX) {
                st.apply(op).map_err(|e| e.to_string())?;
                *memo = KeyMemo::default();
                if sync_styles(&mut core.document, &st.reg)? {
                    core.rebuild_resolved_styles();
                }
                continue;
            }
        }
        let body = match op {
            HwpOp::Text(t) => st
                .seq_ids(SECS)
                .iter()
                .position(|&sid| body_key(sid) == t.key)
                .map(|si| (si, t.key.clone())),
            _ => None,
        };
        if body.as_ref().is_some_and(|(si, _)| *si >= core.document.sections.len()) {
            return Err("받은 변경의 구역이 문서에 없다".into());
        }
        let Some((si, key)) = body else {
            let key = match op {
                HwpOp::Text(t) => &t.key,
                HwpOp::Reg(r) => &r.key,
                HwpOp::Seq(s) => &s.key,
            };
            let table = table_of(st, key);
            if let Some(tid) = table {
                old_lay.entry(tid).or_insert_with(|| Layout::of(st, tid));
                touched.insert(tid);
                // 칸 글이 늘어 표 높이만 바뀐 것(`t:*:obj`)은 편집기 칸 입력도 내는 것이라 칸 글과 같이 본다.
                let light = match op {
                    HwpOp::Text(t) => t.key.starts_with("c:"),
                    HwpOp::Reg(r) => {
                        r.key == format!("t:{tid}:obj")
                            && super::table::height_only(st.reg.0.get(&r.key), r.value.as_ref())
                    }
                    HwpOp::Seq(_) => false,
                };
                if !light {
                    heavy.insert(tid);
                }
            }
            let held = table.is_some() || inner_owner(key).is_some();
            if let (true, HwpOp::Text(t)) = (held, op) {
                // 상태에 없는 칸·그릇 글(기본 빈 문단)은 None으로 둔다: `st.story`의 빈 글과 다르다. 글을 다 지워
                // 빈 채로 남은 것도 같다(문서는 기본 빈 문단을 갖는다).
                old_story
                    .entry(t.key.clone())
                    .or_insert_with(|| st.text.0.get(&t.key).filter(|d| !d.is_empty()).cloned());
                if table.is_none() {
                    inner.insert(t.key.clone());
                }
            }
            let n = note_count(&st.story(key));
            st.apply(op).map_err(|e| e.to_string())?;
            check_size(st, key)?;
            if let HwpOp::Text(t) = op {
                notes |= n != note_count(&st.story(&t.key));
            }
            continue;
        };
        let before = st.story(&key);
        st.apply(op).map_err(|e| e.to_string())?;
        let after = st.story(&key);
        let st = &*st;
        // 새로 들어온 embed는 상태로 만든다(표 속·그릇 글까지).
        let had: BTreeSet<u64> = obj_ids(&before).into_iter().collect();
        let kinds: HashMap<u64, String> = obj_kinds(&after).into_iter().collect();
        let new_objs: Vec<(u64, &String)> = kinds
            .iter()
            .filter(|(id, _)| !had.contains(id))
            .map(|(id, k)| (*id, k))
            .collect();
        notes |= note_count(&before) != note_count(&after);
        // 새 서식은 문단을 맞추기 전에 서식표에 넣고, 다시 흘리기 전에 해소한다. 열쇠 표는 한 번만
        // 만들고, 넣은 것이 있을 때만 다시 만든다.
        let mut interned = false;
        let (changed, built, built_objs) = loop {
            // 서식표와 문단을 나눠 빌린다(열쇠 해석은 서식표, 맞추기는 문단).
            let Document {
                doc_info,
                bin_data_content,
                sections,
                ..
            } = &mut core.document;
            let keys = Keys::with_memo(doc_info, bin_data_content, std::mem::take(memo));
            let mut need = used_keys(&after);
            story_bins(st, &after, &mut need);
            for &(id, kind) in &new_objs {
                obj_keys(st, id, kind, &keys, &mut need);
            }
            let missing: Vec<String> = need.into_iter().filter(|k| lacks(&keys, k)).collect();
            if missing.is_empty() {
                let mut pj = Project {
                    st,
                    keys: &keys,
                    old_lay: &HashMap::new(),
                    old_story: &HashMap::new(),
                    fresh: Vec::new(),
                    made: Vec::new(),
                    added: BTreeSet::new(),
                    building: Vec::new(),
                };
                let mut err = None;
                let r = reconcile(
                    &mut sections[si].paragraphs,
                    &before,
                    &after,
                    &keys,
                    &mut |id| {
                        let kind = kinds.get(&id).map_or("", String::as_str);
                        pj.make_obj(id, kind).map_err(|e| err = Some(e)).ok()
                    },
                );
                if let Some(e) = err {
                    return Err(e);
                }
                // 개체를 지으면 서식·그림을 넣었을 수 있다.
                let built = !(pj.fresh.is_empty() && pj.made.is_empty() && pj.added.is_empty());
                let (fresh, made) = (pj.fresh, pj.made);
                if !built {
                    *memo = keys.into_memo();
                }
                break (r.map_err(|e| e.to_string())?, fresh, made);
            }
            if interned {
                return Err(format!("서식 열쇠 {}를 넣었는데 찾지 못한다", missing[0]));
            }
            drop(keys);
            for k in &missing {
                intern_any(&mut core.document, &st.reg, k)?;
            }
            core.rebuild_resolved_styles();
            interned = true;
        };
        // 방금 상태로 지은 표·개체는 그 앞 op에서 기억한 받기 전 모습이 맞지 않으니 잊는다.
        for tid in &built {
            touched.remove(tid);
            old_lay.remove(tid);
        }
        old_story.retain(|k: &String, _| {
            table_of(st, k).is_none_or(|t| !built.contains(&t))
                && inner_owner(k).is_none_or(|o| !built.contains(&o) && !built_objs.contains(&o))
        });
        inner.retain(|k| old_story.contains_key(k));
        fresh.extend(built);
        made.extend(built_objs);
        refresh(core, si, changed);
    }
    // 개체를 담는 글이나 행·열(숨은 칸이 다시 보임)을 받았으면 문서 전체 깊이를 다시 잰다(묶음을 나눠 깊게 쌓기).
    let nests = ops.iter().any(|op| match op {
        HwpOp::Text(t) => !obj_ids(&t.delta).is_empty(),
        HwpOp::Seq(s) => matches!(s.op, SeqOp::Ins { .. }) && (s.key.starts_with("rows:") || s.key.starts_with("cols:")),
        HwpOp::Reg(_) => false,
    });
    if nests {
        check_nest(st)?;
    }
    let synced = !(touched.is_empty()
        && fresh.is_empty()
        && made.is_empty()
        && objs.is_empty()
        && inner.is_empty());
    if synced {
        let seen = Seen {
            touched: &touched,
            heavy: &heavy,
            fresh: &fresh,
            made: &made,
            objs: &objs,
            inner: &inner,
        };
        sync_tables(st, core, &seen, &old_lay, &old_story)?;
    }
    if synced || !secs.is_empty() {
        *memo = KeyMemo::default();
    }
    let numbered = sync_sections(st, core, &secs)?;
    let shaped =
        numbered || !objs.is_empty() || ops.iter().any(|op| matches!(op, HwpOp::Text(_)));
    if shaped {
        separate_field_ids(core);
        // 자동 번호(캡션·쪽 번호 …)는 상태에 없다: 개체·글이 바뀌면 문서 차례로 다시 매긴다(편집 명령이
        // 캡션을 달고 뗄 때와 같은 것).
        crate::parser::assign_auto_numbers(&mut core.document);
    }
    if notes || shaped {
        // 각주·미주 번호는 상태에 없다(문서 순서로 매기는 값): 들고 나간 뒤 다시 매긴다.
        core.refresh_footnote_numbers(0);
        core.refresh_endnote_numbers(usize::MAX);
    }
    // 쪽 나누기는 여기서 한 번(표·개체만 바뀐 받기 포함).
    if notes || shaped || synced {
        core.paginate_if_needed();
    }
    Ok(())
}

/// 바뀐 구역 레지스터를 문서 구역에 쓰고, 구역 설정 명령처럼 본문을 다시 접고 다시 짠다. 시작 번호가
/// 바뀌었으면 참을 돌려준다(자동 번호를 다시 매긴다).
fn sync_sections(st: &HwpDoc, core: &mut DocumentCore, sids: &BTreeSet<u64>) -> Result<bool, String> {
    let order = st.seq_ids(SECS);
    let (mut any, mut numbered) = (false, false);
    for &sid in sids {
        let Some(si) = order.iter().position(|&s| s == sid) else {
            continue;
        };
        if si >= core.document.sections.len() {
            continue;
        }
        let reg = |name: &str| st.reg.0.get(&sec_reg(sid, name)).cloned();
        let mut need = Vec::new();
        for name in sec_props() {
            if let Some(v) = reg(name) {
                sec_refs(name, &v, &mut need);
            }
        }
        let missing: Vec<String> = {
            let keys = Keys::new(&core.document);
            need.into_iter().filter(|k| lacks(&keys, k)).collect()
        };
        for k in &missing {
            intern_any(&mut core.document, &st.reg, k)?;
        }
        if !missing.is_empty() {
            core.rebuild_resolved_styles();
        }
        let wrap = core.body_wrap_width(si);
        let grid = core.document.sections[si].section_def.cell_grid();
        let changed = {
            let Document {
                doc_info,
                bin_data_content,
                sections,
                ..
            } = &mut core.document;
            let keys = Keys::of(doc_info, bin_data_content);
            put_section(&mut sections[si], &reg, &keys)?
        };
        if changed.is_empty() {
            continue;
        }
        any = true;
        numbered |= changed.iter().any(|n| matches!(*n, "pn" | "pic" | "tbl" | "eq"));
        // `set_section_def_native`·`set_page_def_native`와 같은 뒤처리.
        core.refit_cell_grid(si, grid);
        if core.body_wrap_width(si) != wrap {
            core.reflow_body_paragraphs_in_section(si);
        }
    }
    if any {
        core.recompose_all_with_horizontal_shaping();
        core.mark_all_sections_dirty();
        core.paginate();
    }
    Ok(numbered)
}

/// 여러 쪽이 동시에 만든 누름틀·메모는 각자 `최댓값 + 1`로 필드 id와 메모 번호를 받아 겹칠 수 있다.
/// 문서 차례로 앞의 것은 그대로 두고 뒤에 겹친 것에 새 값을 준다. 모든 쪽이 같은 상태에서 같은
/// 계산을 하니 같은 값이 되고, 바뀐 개체 값은 반영 뒤 맞춤으로 상태에 들어간다. 겹치지 않으면 손대지
/// 않는다(불러온 문서의 id는 그대로).
fn separate_field_ids(core: &mut DocumentCore) {
    use crate::document_core::queries::memo_query::{is_memo_field, max_memo_number, memo_number};
    let mut max_id = core.next_click_here_field_id().saturating_sub(1);
    let mut max_memo = max_memo_number(&core.document);
    let (mut ids, mut memos) = (BTreeSet::new(), BTreeSet::new());
    let mut fix = |p: &mut Paragraph, ci: usize| {
        let Some(Control::Field(f)) = p.controls.get_mut(ci) else {
            return;
        };
        if f.field_id != 0 && !ids.insert(f.field_id) {
            let old = f.field_id;
            max_id += 1;
            f.field_id = max_id;
            ids.insert(max_id);
            for r in p.field_ranges.iter_mut() {
                if r.control_idx == ci && r.end_field_id == old {
                    r.end_field_id = max_id;
                }
            }
        }
        let Some(Control::Field(f)) = p.controls.get_mut(ci) else {
            return;
        };
        if is_memo_field(f) {
            let n = memo_number(f);
            if n != 0 && !memos.insert(n) {
                max_memo += 1;
                memos.insert(max_memo);
                set_memo_number(f, max_memo);
            }
        }
    };
    for sec in &mut core.document.sections {
        each_control(&mut sec.paragraphs, &mut fix);
    }
}

/// 메모 번호: `memo_index`와 명령 문자열의 셋째 칸(`MEMO/모양/번호/…`)을 함께 바꾼다.
fn set_memo_number(f: &mut crate::model::control::Field, n: u32) {
    f.memo_index = n;
    let mut parts: Vec<String> = f.command.split('/').map(str::to_string).collect();
    if let Some(t) = parts.get_mut(2) {
        *t = n.to_string();
        f.command = parts.join("/");
    }
}

/// 문단들의 모든 컨트롤을 문서 차례로(표 칸·개체 안 문단까지) 돈다.
fn each_control(paras: &mut [Paragraph], f: &mut dyn FnMut(&mut Paragraph, usize)) {
    for p in paras {
        for ci in 0..p.controls.len() {
            f(p, ci);
            let c = &mut p.controls[ci];
            if let Control::Table(t) = c {
                for cell in &mut t.cells {
                    each_control(&mut cell.paragraphs, f);
                }
            }
            for (_, inner) in super::object::containers(c) {
                each_control(inner, f);
            }
        }
    }
}

/// 스토리의 각주·미주 수.
fn note_count(d: &Delta) -> usize {
    obj_kinds(d)
        .iter()
        .filter(|(_, k)| k == "fn" || k == "en")
        .count()
}

/// 열쇠(서식 열쇠나 그림 자료 `bin.`)가 문서에 없는가.
fn lacks(keys: &Keys, k: &str) -> bool {
    if k.starts_with("bin.") {
        keys.find_bin(k).is_none()
    } else {
        keys.lookup(k).is_none()
    }
}

/// 상태의 값으로 열쇠를 문서에 넣는다(서식표 항목이나 그림 자료).
fn intern_any(doc: &mut Document, reg: &craft_collab_ot::reg::RegDoc, k: &str) -> Result<(), String> {
    if k.starts_with("bin.") {
        return ensure_bin(doc, reg, k);
    }
    let mut added = false;
    intern(doc, reg, k, 0, &mut added).map(|_| ())
}

/// 반영한 표의 칸 문단을 다시 흘릴 자리: (구역, 문단, 표까지 경로, 표 controls 색인, 칸마다 다시 흘릴 문단 수
/// (0이면 그 칸은 그대로), 칸 글만 바뀌었나). 칸 글만 바뀐 표는 편집기 칸 입력처럼 바깥 문단만 다시 조판한다.
type Reflow = (usize, usize, Vec<(usize, usize, usize)>, usize, Vec<usize>, bool);

/// 개체 그릇 문단을 다시 흘리는 길(편집 명령이 쓰는 것과 같은 것).
#[derive(Clone, Copy, PartialEq)]
enum Flow {
    /// 경로로 닿는 그릇(글상자·그림 캡션·머리말/꼬리말): 경로 칸 번호.
    Path(usize),
    /// 본문 표 캡션(칸 번호 65534).
    TableCap,
    /// 본문 각주·미주.
    Note,
    /// 편집 명령이 없는 그릇(숨은 설명·메모·도형 캡션 …): 문단은 다시 흘리지 않는다(메모처럼 둘레만).
    None,
}

/// 반영한 개체 그릇: (구역, 문단, 개체까지 경로, 경로로 닿는가, 개체 controls 색인, 길, 문단 수).
type InnerReflow = (usize, usize, Vec<(usize, usize, usize)>, bool, usize, Flow, usize);

/// 이번 받기에서 바뀐 것들.
struct Seen<'s> {
    /// 속이 바뀐 표.
    touched: &'s BTreeSet<u64>,
    /// 그 가운데 칸 글 말고도 바뀐 것이 있는 표.
    heavy: &'s BTreeSet<u64>,
    /// 본문 글을 맞추며 새로 지은 표.
    fresh: &'s [u64],
    /// 본문 글을 맞추며 새로 만든 표 밖 개체.
    made: &'s [u64],
    /// 값(`o:`)이 바뀐 개체.
    objs: &'s BTreeSet<u64>,
    /// 글이 바뀐 개체 그릇 스토리.
    inner: &'s BTreeSet<String>,
}

#[cfg(test)]
thread_local! {
    /// 받기에서 구역 전체를 다시 조판한 횟수(시험용).
    pub(crate) static SECTION_RECOMPOSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 바뀐 표·개체·그릇을 상태에 맞추고, 그 문단을 다시 흘린 뒤 구역(칸 글만 바뀐 표는 바깥 문단)을 다시 조판한다.
fn sync_tables(
    st: &HwpDoc,
    core: &mut DocumentCore,
    seen: &Seen,
    old_lay: &HashMap<u64, Layout>,
    old_story: &HashMap<String, Option<Delta>>,
) -> Result<(), String> {
    let mut need = BTreeSet::new();
    {
        let keys = Keys::new(&core.document);
        for &tid in seen.touched {
            table_keys(st, tid, &keys, &mut need);
        }
        for &id in seen.objs {
            if let Some(v) = st.reg.0.get(&super::object::obj_key(id)) {
                need.extend(super::object::value_bins(v));
            }
            obj_keys(st, id, "", &keys, &mut need);
        }
        for k in seen.inner {
            let d = st.story(k);
            need.extend(used_keys(&d));
            story_bins(st, &d, &mut need);
            for (id, kind) in obj_kinds(&d) {
                obj_keys(st, id, &kind, &keys, &mut need);
            }
        }
        need.retain(|k| lacks(&keys, k));
    }
    if !need.is_empty() {
        for k in &need {
            intern_any(&mut core.document, &st.reg, k)?;
        }
        core.rebuild_resolved_styles();
    }
    let mut reflow: Vec<Reflow> = Vec::new();
    let mut inner_reflow: Vec<InnerReflow> = Vec::new();
    let mut body = BTreeSet::new();
    {
        let Document {
            doc_info,
            bin_data_content,
            sections,
            ..
        } = &mut core.document;
        let keys = Keys::of(doc_info, bin_data_content);
        let mut pj = Project {
            st,
            keys: &keys,
            old_lay,
            old_story,
            fresh: Vec::new(),
            made: Vec::new(),
            added: BTreeSet::new(),
            building: Vec::new(),
        };
        let secs = st.seq_ids(SECS);
        // 같은 개체가 두 자리에 있는 id(동시에 같은 개체를 다시 넣어 잠깐 생긴다. 받은 쪽이 뒤 자리를 지워 맞춘다).
        let mut count: HashMap<u64, usize> = HashMap::new();
        for d in st.text.0.values() {
            for id in obj_ids(d) {
                *count.entry(id).or_default() += 1;
            }
        }
        let dups: BTreeSet<u64> = count.into_iter().filter(|(_, n)| *n > 1).map(|(id, _)| id).collect();
        let mut walk = Walk {
            pj: &mut pj,
            seen,
            dups: &dups,
            reflow: &mut reflow,
            inner_reflow: &mut inner_reflow,
            body: &mut body,
            si: 0,
            pi: 0,
            blind: 0,
        };
        for (si, sec) in sections.iter_mut().enumerate() {
            walk.si = si;
            let sid = secs.get(si).ok_or("구역 수가 상태와 다르다")?;
            let story = st.story(&body_key(*sid));
            walk.list(&mut sec.paragraphs, &story, &mut Vec::new(), None)?;
        }
    }
    for (si, pi) in body {
        refresh(
            core,
            si,
            Changed {
                start: pi,
                removed: 1,
                inserted: 1,
            },
        );
    }
    let mut secs = BTreeSet::new();
    let mut outer = BTreeSet::new();
    for (si, pi, prefix, ci, paras, light) in reflow {
        let mut path = prefix.clone();
        path.push((ci, 0, 0));
        for (cell, n) in paras.into_iter().enumerate() {
            if n == 0 {
                continue;
            }
            path.last_mut().expect("경로").1 = cell;
            for cpi in 0..n {
                core.reflow_cell_paragraph_by_path(si, pi, &path, cpi);
            }
            core.recalculate_cell_paragraph_vpos_by_path(si, pi, &path, 0, None);
        }
        let top = prefix.first().map_or(ci, |e| e.0);
        core.mark_cell_control_dirty(si, pi, top);
        if light {
            outer.insert((si, pi));
        } else {
            secs.insert(si);
        }
    }
    // 그릇 글은 그 편집 명령과 같은 길로 다시 흘린다(경로로 닿지 않는 깊은 곳은 그리기 때 짠다).
    for (si, pi, prefix, reach, ci, flow, n) in inner_reflow {
        match (reach, flow, prefix.is_empty()) {
            (true, Flow::Path(idx), _) => {
                let mut path = prefix.clone();
                path.push((ci, idx, 0));
                for cpi in 0..n {
                    core.reflow_cell_paragraph_by_path(si, pi, &path, cpi);
                }
                core.recalculate_cell_paragraph_vpos_by_path(si, pi, &path, 0, None);
            }
            (true, Flow::TableCap, true) => {
                for cpi in 0..n {
                    core.reflow_cell_paragraph(si, pi, ci, 65534, cpi);
                }
            }
            (true, Flow::Note, true) => {
                for cpi in 0..n {
                    core.reflow_footnote_paragraph(si, pi, ci, cpi);
                }
            }
            _ => {}
        }
        let top = prefix.first().map_or(ci, |e| e.0);
        core.mark_cell_control_dirty(si, pi, top);
        secs.insert(si);
    }
    // 표 구조 명령(insert_table_row_native 등)과 같은 뒤처리. 칸 글만 바뀐 표는 그 바깥 문단만 다시 조판한다
    // (조판 캐시도 비운다). 쪽 나누기는 `apply_remote` 끝에서 한 번 한다.
    for &(si, pi) in &outer {
        if !secs.contains(&si) {
            core.document.sections[si].raw_stream = None;
            core.recompose_paragraph(si, pi);
        }
    }
    for si in secs {
        core.document.sections[si].raw_stream = None;
        #[cfg(test)]
        SECTION_RECOMPOSES.with(|n| n.set(n.get() + 1));
        core.recompose_section(si);
    }
    Ok(())
}

/// 문단 목록(본문·칸·그릇)을 따라 내려가며 바뀐 표·개체·그릇을 맞추고 다시 흘릴 자리를 모은다.
struct Walk<'p, 'a> {
    pj: &'p mut Project<'a>,
    seen: &'p Seen<'p>,
    /// 두 자리에 있는 개체 id. 그 그릇은 자리마다 따로 짓거나 고쳐져 받기 전 스토리와 맞지 않을 수 있다.
    dups: &'p BTreeSet<u64>,
    reflow: &'p mut Vec<Reflow>,
    inner_reflow: &'p mut Vec<InnerReflow>,
    /// 다시 흘릴 본문 문단(구역, 문단).
    body: &'p mut BTreeSet<(usize, usize)>,
    si: usize,
    /// 지금 내려가는 본문 문단.
    pi: usize,
    /// 경로로 닿지 않는 그릇(각주·표 캡션·숨은 설명 …) 안에 몇 겹 들어왔는가.
    blind: usize,
}

impl Walk<'_, '_> {
    /// 문단 목록 `paras`(스토리 `story`)의 개체들. `host`는 이 목록을 담은 (개체 controls 색인, 경로 칸
    /// 번호)이고 본문이면 None. 이 목록 문단을 다시 흘려야 하면 참.
    fn list(
        &mut self,
        paras: &mut [Paragraph],
        story: &Delta,
        prefix: &mut Vec<(usize, usize, usize)>,
        host: Option<(usize, usize)>,
    ) -> Result<bool, String> {
        let ids = obj_ids(story);
        let order = obj_order(paras);
        if ids.len() != order.len() {
            return Err("개체 수가 상태와 다르다".into());
        }
        let mut changed = false;
        for (id, (pi, ci)) in ids.into_iter().zip(order) {
            match host {
                Some((hci, idx)) => prefix.push((hci, idx, pi)),
                None => self.pi = pi,
            }
            let r = self.control(&mut paras[pi], ci, id, prefix);
            if host.is_some() {
                prefix.pop();
            }
            if r? {
                changed = true;
                if host.is_none() {
                    self.body.insert((self.si, pi));
                }
            }
        }
        Ok(changed)
    }

    /// 개체 `p.controls[ci]`(id `id`): 표 속, 값, 그릇 글. 담은 문단을 다시 흘려야 하면 참.
    fn control(
        &mut self,
        p: &mut Paragraph,
        ci: usize,
        id: u64,
        prefix: &mut Vec<(usize, usize, usize)>,
    ) -> Result<bool, String> {
        let mut changed = false;
        if let Control::Table(t) = &mut p.controls[ci] {
            self.table(t, id, prefix, ci)?;
        } else if self.seen.objs.contains(&id) {
            changed |= update_obj(self.pj, p, ci, id)?;
        }
        // 이번에 지은 개체는 그릇 글도 이미 상태 모습이다(다시 흘리기만 한다).
        let built = self.pj.made.contains(&id) || self.pj.fresh.contains(&id);
        let new = built || self.seen.made.contains(&id) || self.seen.fresh.contains(&id);
        let flows = flows(&p.controls[ci]);
        let (st, keys) = (self.pj.st, self.pj.keys);
        for ((name, paras), flow) in containers(&mut p.controls[ci]).into_iter().zip(flows) {
            let key = inner_key(id, &name);
            let after = cell_story(st, &key, keys);
            let empty = || paras_to_delta(&[Paragraph::new_empty()], keys, &mut |_, _, _| 0);
            let before = match self.pj.old_story.get(&key) {
                // 겹친 개체는 이 자리 그릇의 지금 글에서 맞춘다(안 개체 id는 모르므로 안 개체는 다시 짓는다).
                _ if self.dups.contains(&id) => Some(paras_to_delta(paras, keys, &mut |_, _, _| 0)),
                _ if built => None,
                Some(Some(d)) => Some(d.clone()),
                Some(None) => Some(empty()),
                None if self.pj.added.contains(&key) => Some(empty()),
                None => None,
            };
            let mut re = new;
            if let Some(before) = before {
                self.pj.cell_paras(paras, &before, &after)?;
                re = true;
            }
            let blind = !matches!(flow, Flow::Path(_));
            let idx = if let Flow::Path(i) = flow { i } else { 0 };
            self.blind += usize::from(blind);
            let r = self.list(paras, &after, prefix, Some((ci, idx)));
            self.blind -= usize::from(blind);
            re |= r?;
            if re {
                let reach = self.blind == 0;
                self.inner_reflow
                    .push((self.si, self.pi, prefix.clone(), reach, ci, flow, paras.len()));
                changed = true;
            }
        }
        Ok(changed)
    }

    fn table(
        &mut self,
        t: &mut Table,
        tid: u64,
        prefix: &mut Vec<(usize, usize, usize)>,
        ci: usize,
    ) -> Result<(), String> {
        let built = self.seen.fresh.contains(&tid) || self.pj.fresh.contains(&tid);
        let rebuilt = !built && self.seen.touched.contains(&tid);
        if rebuilt {
            self.pj.rebuild(t, tid)?;
        }
        let mut reflow = built || rebuilt;
        let lay = Layout::of(self.pj.st, tid);
        // 본문 표에서 칸 글만 바뀌었으면(행·열 배치와 속성은 그대로) 바뀐 칸만 다시 흘린다(C1).
        let light = rebuilt
            && prefix.is_empty()
            && !self.seen.heavy.contains(&tid)
            && self.pj.old_lay.get(&tid).is_some_and(|old| *old == lay);
        if lay.is_empty() {
            self.push_reflow(reflow, t, prefix, ci, None);
            return Ok(());
        }
        let mut cells = Vec::with_capacity(t.cells.len());
        for (cell_idx, cell) in t.cells.iter_mut().enumerate() {
            let (Some(&r), Some(&c)) = (lay.rows.get(cell.row as usize), lay.cols.get(cell.col as usize))
            else {
                return Err("표 칸이 상태 행·열 밖에 있다".into());
            };
            let key = cell_key(r, c);
            let story = cell_story(self.pj.st, &key, self.pj.keys);
            let changed = self.list(&mut cell.paragraphs, &story, prefix, Some((ci, cell_idx)))?;
            reflow |= changed;
            cells.push(changed || self.pj.old_story.contains_key(&key));
        }
        self.push_reflow(reflow, t, prefix, ci, light.then_some(cells));
        Ok(())
    }

    /// `only`: 칸 글만 바뀐 표에서 다시 흘릴 칸(나머지 칸은 그대로 둔다). 없으면 모든 칸.
    fn push_reflow(
        &mut self,
        yes: bool,
        t: &Table,
        prefix: &[(usize, usize, usize)],
        ci: usize,
        only: Option<Vec<bool>>,
    ) {
        // 경로로 닿지 않는 그릇 속 표는 편집 명령도 없다: 그리기 때 짠다.
        if yes && self.blind == 0 {
            let paras = t
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| match &only {
                    Some(o) if !o[i] => 0,
                    _ => c.paragraphs.len(),
                })
                .collect();
            self.reflow
                .push((self.si, self.pi, prefix.to_vec(), ci, paras, only.is_some()));
        }
    }
}

/// 개체 그릇마다([`containers`] 차례) 다시 흘리는 길. 글상자 경로 번호는 묶음 속까지 센 글상자 차례
/// (`get_textbox_at_mut`와 같다).
fn flows(c: &Control) -> Vec<Flow> {
    let mut tb = 0;
    super::object::container_lists(c)
        .into_iter()
        .map(|(name, _)| match c {
            Control::Shape(_) if name.ends_with("tb") => {
                tb += 1;
                Flow::Path(tb - 1)
            }
            Control::Picture(_) | Control::Header(_) | Control::Footer(_) => Flow::Path(0),
            Control::Table(_) => Flow::TableCap,
            Control::Footnote(_) | Control::Endnote(_) => Flow::Note,
            _ => Flow::None,
        })
        .collect()
}

/// 문서 개체 `p.controls[ci]`를 상태 값 `o:<id>`에 맞춘다(안 문단·각주 번호는 그대로). 바꿨으면 참.
/// 새로 생긴 그릇(새 캡션 등)은 `pj.added`에 적어 상태 글로 채우게 한다.
fn update_obj(pj: &mut Project, p: &mut Paragraph, ci: usize, id: u64) -> Result<bool, String> {
    let Some(v) = pj.st.reg.0.get(&super::object::obj_key(id)) else {
        return Ok(false);
    };
    p.align_ctrl_data_records();
    let data = p.ctrl_data_records[ci].as_deref();
    if obj_value(&p.controls[ci], data, pj.keys).0 == *v {
        return Ok(false);
    }
    let (mut c, data) = from_value(v, pj.keys)?;
    for name in keep_inner(&mut p.controls[ci], &mut c) {
        pj.added.insert(inner_key(id, &name));
    }
    p.controls[ci] = c;
    p.ctrl_data_records[ci] = data;
    p.invalidate_layout_inputs();
    Ok(true)
}

/// 고친 구역을 다시 조판한다. 원본 스트림은 버린다(저장이 모델에서 다시 쓴다).
fn refresh(core: &mut DocumentCore, si: usize, changed: Changed) {
    if changed.removed == 0 && changed.inserted == 0 {
        return;
    }
    core.document.sections[si].raw_stream = None;
    let paras = &core.document.sections[si].paragraphs;
    let first = changed.start.min(paras.len() - 1);
    // 문단 편집과 같은 차례: 다시 흘리기 → 세로 위치 → 조판 → 쪽 나누기.
    let stored_end = crate::renderer::composer::paragraph_flow_end(&paras[first]);
    for pi in changed.start..changed.start + changed.inserted {
        core.reflow_paragraph(si, pi);
    }
    // 새로 생긴 문단(나누기·붙여 넣기의 뒤쪽)의 세로 위치 0은 쪽 나눔 표시가 아니라 아직 안 정한 값이다. 편집기
    // 나누기처럼 그 범위를 넘겨 흐름에 잇는다. 넘기지 않으면 0을 쪽 나눔으로 지켜 보낸 쪽과 줄 배치가 갈라진다.
    let common = changed.removed.min(changed.inserted);
    let fresh = (changed.inserted > common).then(|| changed.start + common..changed.start + changed.inserted);
    let hwp3 = core.document.layout_profile().hwp3_layout();
    crate::renderer::composer::recalculate_section_vpos(
        &mut core.document.sections[si].paragraphs,
        first,
        fresh,
        stored_end,
        &core.styles,
        core.dpi,
        hwp3,
    );
    // 편집 명령과 같게 바뀐 문단만 다시 조판한다(구역 전체 조판·쪽 나누기는 키 하나에 너무 크다). 쪽 나누기는
    // `apply_remote` 끝에서 한 번 한다.
    core.flush_cell_format_vpos();
    for pi in changed.start..changed.start + common {
        core.recompose_paragraph(si, pi);
    }
    for pi in changed.start + common..changed.start + changed.inserted {
        core.insert_composed_paragraph(si, pi);
    }
    for _ in changed.inserted..changed.removed {
        core.remove_composed_paragraph(si, changed.start + changed.inserted);
    }
}

#[cfg(test)]
pub(crate) mod tests;
