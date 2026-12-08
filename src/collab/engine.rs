//! 문서 <-> 동시 편집 상태: 처음 상태 만들기, 내 편집을 op로 뽑기(상태와 문서의 차분), 원격 op 반영.
//!
//! 지금은 구역 본문 스토리(`s:<구역 id>`)와 서식표(내용 열쇠 `k:`·스타일 `sty:`)를 다룬다.
//! 표·개체 안 글·구역 정보는 다음 단계에서 붙인다.

use craft_collab_ot::core::Doc;
use craft_collab_ot::reg::RegOp;
use craft_collab_ot::seq::SeqOp;
use craft_collab_ot::text::{Delta, Insert, Op};
use serde_json::{json, Value};
use std::collections::BTreeSet;

use super::formats::{ensure_key, intern, sync_styles, Keys, Tbl, STY_PREFIX};
use super::reconcile::{reconcile, Changed};
use super::state::{text_op, HwpDoc, HwpOp, IdGen, KeyedSeq};
use super::story::{paras_to_delta, K_CHAR, K_PARA};
use super::table::capture_tables;
use crate::document_core::DocumentCore;
use crate::model::control::Control;
use crate::model::document::Document;
use crate::model::paragraph::Paragraph;

/// 구역 목록 키.
pub const SECS: &str = "secs";

pub fn body_key(sec_id: u64) -> String {
    format!("s:{sec_id}")
}

/// 문서의 처음 상태. 구역·개체 id는 `ids`에서 문서 순서로 받는다(같은 문서·같은 `ids`면 어느 쪽이 열어도 같다).
/// 열기 전에 문서를 저장본 모습으로 맞춘다([`DocumentCore::settle_grown_table_heights`]).
pub fn open_state(core: &mut DocumentCore, ids: &mut dyn IdGen) -> Result<HwpDoc, String> {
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
    let info = &core.document.doc_info;
    let mut tables = vec![
        Tbl::Border,
        Tbl::Tab,
        Tbl::Char,
        Tbl::Numbering,
        Tbl::Bullet,
        Tbl::Para,
    ];
    tables.extend((0..info.font_faces.len()).map(Tbl::Font));
    let mut sets = Vec::new();
    for t in tables {
        let n = match t {
            Tbl::Font(s) => info.font_faces[s].len(),
            Tbl::Border => info.border_fills.len(),
            Tbl::Tab => info.tab_defs.len(),
            Tbl::Char => info.char_shapes.len(),
            Tbl::Numbering => info.numberings.len(),
            Tbl::Bullet => info.bullets.len(),
            Tbl::Para => info.para_shapes.len(),
        };
        for i in 0..n {
            if let Some(k) = keys.key(t, i) {
                ensure_key(&st.reg, &keys, &k, &mut sets)?;
            }
        }
    }
    style_sets(&st, &keys, &mut sets)?;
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

/// 스토리 하나: 상태 `old`와 문서 문단의 차이(새 개체에 id를 준 것, 없으면 `None`)와 바뀐 뒤 스토리.
pub(super) fn story_diff(
    old: &Delta,
    paras: &[Paragraph],
    keys: &Keys,
    ids: &mut dyn IdGen,
) -> Result<(Option<Delta>, Delta), String> {
    let now = paras_to_delta(paras, keys, &mut |_, _, _| 0);
    let change = story_change(&erase_ids(old), &now);
    if change
        .ops()
        .iter()
        .all(|op| matches!(op, Op::Retain { attrs: None, .. }))
    {
        return Ok((None, old.clone()));
    }
    let change = assign_ids(&change, ids)?;
    let new = old.compose_checked(&change)?;
    Ok((Some(change), new))
}

/// 문서가 상태에서 달라진 만큼을 op로 뽑아 상태에 적용하고 돌려준다(바뀐 게 없으면 빈 목록).
pub fn capture(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ids: &mut dyn IdGen,
) -> Result<Vec<HwpOp>, String> {
    // 상태는 저장본과 같은 값을 싣는다: 저장할 때 키울 표 높이를 먼저 문서에 적는다.
    core.settle_grown_table_heights();
    let core = &*core;
    let secs = st.seq_ids(SECS);
    if secs.len() != core.document.sections.len() {
        return Err("구역 수 변경은 아직 동시 편집에 싣지 못한다".into());
    }
    let keys = Keys::new(&core.document);
    // 서식 열쇠·스타일 set은 그것을 쓰는 글 op보다 앞에 낸다(받는 쪽이 글을 맞출 때 값이 있어야 한다).
    let mut sets = Vec::new();
    style_sets(st, &keys, &mut sets)?;
    // 표 속(행·열 목록, 칸 글·속성)은 그 표를 넣는 글 op보다 앞에 낸다.
    let mut inner = Vec::new();
    let mut texts = Vec::new();
    for (sec, sid) in core.document.sections.iter().zip(secs) {
        let key = body_key(sid);
        let (change, story) = story_diff(&st.story(&key), &sec.paragraphs, &keys, ids)?;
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
    }
    let mut out: Vec<HwpOp> = sets
        .into_iter()
        .map(|(k, v)| HwpOp::Reg(RegOp::set(k, v)))
        .collect();
    out.extend(inner);
    out.extend(texts);
    for op in &out {
        st.apply(op).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// 원격 op(이미 내 미확정 편집 뒤로 변환된 것)를 상태와 문서에 반영한다.
pub fn apply_remote(st: &mut HwpDoc, core: &mut DocumentCore, ops: &[HwpOp]) -> Result<(), String> {
    for op in ops {
        if let HwpOp::Reg(r) = op {
            if r.key.starts_with(STY_PREFIX) {
                st.apply(op).map_err(|e| e.to_string())?;
                if sync_styles(&mut core.document, &st.reg)? {
                    core.rebuild_resolved_styles();
                }
                continue;
            }
        }
        let target = match op {
            HwpOp::Text(t) => st
                .seq_ids(SECS)
                .iter()
                .position(|&sid| body_key(sid) == t.key)
                .map(|si| (si, t.key.clone())),
            _ => None,
        };
        let Some((si, key)) = target else {
            st.apply(op).map_err(|e| e.to_string())?;
            continue;
        };
        let before = st.story(&key);
        st.apply(op).map_err(|e| e.to_string())?;
        let after = st.story(&key);
        // 새 서식은 문단을 맞추기 전에 서식표에 넣고, 다시 흘리기 전에 해소한다. 열쇠 표는 한 번만
        // 만들고, 넣은 것이 있을 때만 다시 만든다.
        let mut interned = false;
        let changed = loop {
            // 서식표와 문단을 나눠 빌린다(열쇠 해석은 서식표, 맞추기는 문단).
            let Document {
                doc_info,
                bin_data_content,
                sections,
                ..
            } = &mut core.document;
            let keys = Keys::of(doc_info, bin_data_content);
            let missing: Vec<String> = used_keys(&after)
                .into_iter()
                .filter(|k| {
                    let t = if k.starts_with("ps.") {
                        Tbl::Para
                    } else {
                        Tbl::Char
                    };
                    keys.find(t, k).is_none()
                })
                .collect();
            if missing.is_empty() {
                break reconcile(
                    &mut sections[si].paragraphs,
                    &before,
                    &after,
                    &keys,
                    &mut |_| None::<Control>,
                )
                .map_err(|e| e.to_string())?;
            }
            if interned {
                return Err(format!("서식 열쇠 {}를 넣었는데 찾지 못한다", missing[0]));
            }
            drop(keys);
            let mut added = false;
            for k in &missing {
                intern(&mut core.document, &st.reg, k, 0, &mut added)?;
            }
            core.rebuild_resolved_styles();
            interned = true;
        };
        refresh(core, si, changed);
    }
    Ok(())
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
    let hwp3 = core.document.layout_profile().hwp3_layout();
    crate::renderer::composer::recalculate_section_vpos(
        &mut core.document.sections[si].paragraphs,
        first,
        None,
        stored_end,
        &core.styles,
        core.dpi,
        hwp3,
    );
    core.rebuild_section(si);
}

#[cfg(test)]
mod tests;
