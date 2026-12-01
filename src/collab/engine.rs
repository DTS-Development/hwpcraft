//! 문서 <-> 동시 편집 상태: 처음 상태 만들기, 내 편집을 op로 뽑기(상태와 문서의 차분), 원격 op 반영.
//!
//! 지금은 구역 본문 스토리(`s:<구역 id>`)만 다룬다. 표·개체 안 글·구역 정보는 다음 단계에서 붙인다.

use craft_collab_ot::core::Doc;
use craft_collab_ot::seq::SeqOp;
use craft_collab_ot::text::{Delta, Insert, Op};
use serde_json::{json, Value};

use super::reconcile::{reconcile, Changed};
use super::state::{text_op, HwpDoc, HwpOp, IdGen, KeyedSeq};
use super::story::{paras_to_delta, Formats};
use crate::document_core::DocumentCore;
use crate::model::control::Control;

/// 구역 목록 키.
pub const SECS: &str = "secs";

pub fn body_key(sec_id: u64) -> String {
    format!("s:{sec_id}")
}

/// 문서의 처음 상태. 구역·개체 id는 `ids`에서 문서 순서로 받는다(같은 문서·같은 `ids`면 어느 쪽이 열어도 같다).
pub fn open_state(
    core: &DocumentCore,
    fmt: &dyn Formats,
    ids: &mut dyn IdGen,
) -> Result<HwpDoc, String> {
    let mut st = HwpDoc::default();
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
    Ok(st)
}

/// 개체 id를 지운(`{"o":0,"k":종류}`) 스토리. 차분은 이 꼴끼리 내고, 새로 생긴 개체에만 id를 준다.
fn erase_ids(d: &Delta) -> Delta {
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

/// 문서가 상태에서 달라진 만큼을 op로 뽑아 상태에 적용하고 돌려준다(바뀐 게 없으면 빈 목록).
pub fn capture(
    st: &mut HwpDoc,
    core: &DocumentCore,
    fmt: &dyn Formats,
    ids: &mut dyn IdGen,
) -> Result<Vec<HwpOp>, String> {
    let secs = st.seq_ids(SECS);
    if secs.len() != core.document.sections.len() {
        return Err("구역 수 변경은 아직 동시 편집에 싣지 못한다".into());
    }
    let mut out = Vec::new();
    for (sec, sid) in core.document.sections.iter().zip(secs) {
        let key = body_key(sid);
        let now = paras_to_delta(&sec.paragraphs, fmt, &mut |_, _, _| 0);
        let change = story_change(&erase_ids(&st.story(&key)), &now);
        if change
            .ops()
            .iter()
            .all(|op| matches!(op, Op::Retain { attrs: None, .. }))
        {
            continue;
        }
        let op = text_op(&key, assign_ids(&change, ids)?);
        st.apply(&op).map_err(|e| e.to_string())?;
        out.push(op);
    }
    Ok(out)
}

/// 원격 op(이미 내 미확정 편집 뒤로 변환된 것)를 상태와 문서에 반영한다.
pub fn apply_remote(
    st: &mut HwpDoc,
    core: &mut DocumentCore,
    ops: &[HwpOp],
    fmt: &dyn Formats,
) -> Result<(), String> {
    for op in ops {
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
        let paras = &mut core.document.sections[si].paragraphs;
        let changed = reconcile(paras, &before, &after, fmt, &mut |_| None::<Control>)
            .map_err(|e| e.to_string())?;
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
