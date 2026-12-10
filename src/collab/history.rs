//! 내 편집만 되돌리기(sync 모드).
//!
//! 단계마다 그 편집을 되돌리는 op 열을 쥔다. 남의 편집(받은 op)과 반영 뒤 맞춤(fixup)은 단계가 되지 않고,
//! 쥔 op 열을 그 위로 옮긴다(OT 변환). 그래서 되돌리기는 내 편집만 지우고 남의 편집은 남는다. 같은 값을 남이
//! 뒤에 바꿨으면 그 값은 남의 것이 이긴다(되돌리지 않는다).

use std::collections::HashMap;

use craft_collab_ot::core::{transform_seq, Doc};
use craft_collab_ot::seq::SeqOp;
use craft_collab_ot::text::{Delta, Insert, Op, TextOp};

use super::engine::{apply_local, capture};
use super::story::obj_ids;
use super::state::{HwpDoc, HwpOp, IdGen, KeyedSeq};
use crate::document_core::DocumentCore;

/// 되돌리기 단계 상한(word·grid 편집기 기록과 비슷한 크기).
const MAX_STEPS: usize = 200;

/// 되돌리기·다시 하기 목록. 각 목록은 오래된 단계부터 최신까지, 최신 단계는 지금 상태에, 그 아래 단계는
/// 윗 단계를 되돌린(다시 한) 뒤의 상태에 적용되는 모양이다.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<Vec<HwpOp>>,
    redo: Vec<Vec<HwpOp>>,
}

/// 되돌리기·다시 하기 한 번의 결과.
#[derive(Debug, Default)]
pub struct Stepped {
    /// 보낼 내 편집(되돌린 op + 반영 뒤 맞춤).
    pub ops: Vec<HwpOp>,
}

impl History {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// 내 편집 한 단계(`capture_step`이 준 되돌림). `merge`면 맨 위 단계에 합친다(이어 친 글처럼 한 단계로
    /// 되돌리는 편집). 새 편집은 다시 하기 목록을 비운다.
    pub fn push(&mut self, inverse: Vec<HwpOp>, merge: bool) {
        match self.undo.last_mut() {
            Some(top) if merge => {
                top.splice(0..0, inverse);
            }
            _ => {
                self.undo.push(inverse);
                // 오래된 단계는 버린다: 받은 op마다 목록 전체를 옮기므로 길이가 곧 비용이다.
                if self.undo.len() > MAX_STEPS {
                    self.undo.remove(0);
                }
            }
        }
        self.redo.clear();
    }

    /// 지금 상태에 적용된 남의 op(또는 맞춤)를 두 목록 위로 옮긴다.
    pub fn rebase(&mut self, ops: &[HwpOp]) {
        if ops.is_empty() {
            return;
        }
        rebase_stack(&mut self.undo, ops);
        rebase_stack(&mut self.redo, ops);
    }

    /// 맨 위 단계를 되돌린다. 없으면 `None`.
    pub fn undo(
        &mut self,
        st: &mut HwpDoc,
        core: &mut DocumentCore,
        ids: &mut dyn IdGen,
    ) -> Result<Option<Stepped>, String> {
        // 남의 편집에 다 흡수되어 빈 단계는 건너뛴다(누른 한 번이 아무 일 없이 지나가지 않게).
        let inv = loop {
            let Some(inv) = self.undo.pop() else {
                return Ok(None);
            };
            // 뺀 삽입이 있으면 아래 단계들은 그 삽입이 있던 상태 꼴이므로 없는 꼴로 옮긴다.
            let (inv, gone) = drop_present(inv, st);
            rebase_stack(&mut self.undo, &gone);
            if !inv.is_empty() {
                break inv;
            }
        };
        let back = apply_local(st, core, &inv)?;
        self.redo.push(back);
        Ok(Some(self.settle(inv, st, core, ids)?))
    }

    /// 맨 위 되돌린 단계를 다시 한다. 없으면 `None`.
    pub fn redo(
        &mut self,
        st: &mut HwpDoc,
        core: &mut DocumentCore,
        ids: &mut dyn IdGen,
    ) -> Result<Option<Stepped>, String> {
        let again = loop {
            let Some(again) = self.redo.pop() else {
                return Ok(None);
            };
            // 뺀 삽입이 있으면 아래 단계들은 그 삽입이 있던 상태 꼴이므로 없는 꼴로 옮긴다.
            let (again, gone) = drop_present(again, st);
            rebase_stack(&mut self.redo, &gone);
            if !again.is_empty() {
                break again;
            }
        };
        let back = apply_local(st, core, &again)?;
        self.undo.push(back);
        Ok(Some(self.settle(again, st, core, ids)?))
    }

    /// 반영 뒤 문서가 상태와 다르면(저장본 맞춤 등) 그 차이를 함께 보낸다. 맞춤은 단계가 아니라 목록을
    /// 그 위로 옮긴다.
    fn settle(
        &mut self,
        mut ops: Vec<HwpOp>,
        st: &mut HwpDoc,
        core: &mut DocumentCore,
        ids: &mut dyn IdGen,
    ) -> Result<Stepped, String> {
        let fix = capture(st, core, ids)?;
        self.rebase(&fix);
        ops.extend(fix);
        Ok(Stepped { ops })
    }
}

/// 이미 있는 원소를 다시 넣는 삽입을 뺀다. 같은 원소를 남도 지웠다가(내 지우기는 흡수됨) 다시 넣었거나(크기 바꾸기),
/// 둘이 같은 원소를 함께 지운 뒤 둘 다 되돌리면 내 되돌림의 삽입이 같은 id를 두 번 넣는다. 그런 op가 나가면
/// id로 같은 원소를 가리는 변환이 다른 쪽 지우기를 흡수해 버려 상태가 갈린다. 뺀 삽입 뒤의 op는 그 삽입이
/// 없던 꼴로 옮긴다. 글 스토리의 개체 embed도 같이 본다(한 개체가 두 자리에 생기지 않게). 남은 op와, 원래
/// 목록을 적용한 꼴 → 남은 op를 적용한 꼴로 옮기는 op(아래 단계를 옮기는 데 쓴다)를 돌려준다.
fn drop_present(ops: Vec<HwpOp>, st: &HwpDoc) -> (Vec<HwpOp>, Vec<HwpOp>) {
    let mut extra = extra_objs(&ops, st);
    let mut probe = st.clone();
    let mut out = Vec::with_capacity(ops.len());
    // 뺀 삽입들의 되돌림(그 삽입이 있던 꼴 → 없는 꼴), 뒤 op를 옮기는 데 쓴다.
    let mut gone: Vec<HwpOp> = Vec::new();
    for op in ops {
        let (moved, g2) = transform_seq(std::slice::from_ref(&op), &gone, false);
        gone = g2;
        for op in moved {
            if let HwpOp::Seq(KeyedSeq { key, op: SeqOp::Ins { i, id, .. } }) = &op {
                if probe.seq_ids(key).contains(id) {
                    gone.push(HwpOp::Seq(KeyedSeq { key: key.clone(), op: SeqOp::Del { i: *i, id: *id } }));
                    continue;
                }
            }
            // 개체 embed도 같다: 이미 상태에 있는 개체를 다시 넣으면 한 개체가 두 자리에 생긴다(둘이 같은 개체를
            // 지운 뒤 둘 다 되돌린 경우). 그 삽입만 빼고, 뒤 op는 그 삽입이 없던 꼴로 옮긴다.
            let op = match op {
                HwpOp::Text(t) => match drop_extra_objs(&t, &mut extra) {
                    Some((kept, g)) => {
                        gone.push(HwpOp::Text(g));
                        if kept.delta.ops().iter().all(|o| matches!(o, Op::Retain { attrs: None, .. })) {
                            continue;
                        }
                        HwpOp::Text(kept)
                    }
                    None => HwpOp::Text(t),
                },
                op => op,
            };
            // 적용하지 못하는 op는 아래 apply_local이 알린다.
            let _ = probe.apply(&op);
            out.push(op);
        }
    }
    (out, gone)
}

/// 목록 전체를 적용한 뒤 글 스토리들에 두 번 이상 들어 있게 되는 개체 중 이 목록이 넣는 것의 남는 수(id → 뺄 삽입 수).
/// 목록 전체로 세야 다른 스토리로 옮기는(한 op로 넣고 다른 op로 지우는) 개체를 겹침으로 잘못 보지 않는다.
fn extra_objs(ops: &[HwpOp], st: &HwpDoc) -> HashMap<u64, usize> {
    let mut ins: Vec<u64> = Vec::new();
    for op in ops {
        if let HwpOp::Text(t) = op {
            ins.extend(t.delta.ops().iter().filter_map(embed_obj));
        }
    }
    if ins.is_empty() {
        return HashMap::new();
    }
    let mut end = st.clone();
    for op in ops {
        // 적용하지 못하는 op는 apply_local이 알린다.
        let _ = end.apply(op);
    }
    let mut n: HashMap<u64, usize> = HashMap::new();
    for d in end.text.0.values() {
        for id in obj_ids(d) {
            *n.entry(id).or_default() += 1;
        }
    }
    let mut out = HashMap::new();
    for id in ins {
        // 하나만 남기고 나머지를 뺀다.
        let k = n.get(&id).copied().unwrap_or(0).saturating_sub(1);
        if k > 0 {
            out.insert(id, k);
        }
    }
    out
}

fn embed_obj(o: &Op) -> Option<u64> {
    match o {
        Op::Insert { ins: Insert::Embed(v), .. } => v.get("o").and_then(serde_json::Value::as_u64),
        _ => None,
    }
}

/// 글 op `t`에서 `extra`에 남은 수만큼 그 개체의 embed 삽입을 뺀 op와, 넣은 꼴 → 뺀 꼴로 옮기는 지우기 op를
/// 돌려준다(뺄 것이 없으면 `None`).
fn drop_extra_objs(t: &TextOp, extra: &mut HashMap<u64, usize>) -> Option<(TextOp, TextOp)> {
    if extra.is_empty() {
        return None;
    }
    let (mut kept, mut gone) = (Delta::new(), Delta::new());
    let mut dropped = false;
    for o in t.delta.ops() {
        if let Some(n) = embed_obj(o).and_then(|id| extra.get_mut(&id)).filter(|n| **n > 0) {
            *n -= 1;
            dropped = true;
            gone.push(Op::Delete(o.len()));
            continue;
        }
        if !matches!(o, Op::Delete(_)) {
            gone.push(Op::Retain { n: o.len(), attrs: None });
        }
        kept.push(o.clone());
    }
    dropped.then(|| {
        (
            TextOp { key: t.key.clone(), delta: kept.chop() },
            TextOp { key: t.key.clone(), delta: gone.chop() },
        )
    })
}

/// 남의 op(`remote`, 지금 상태에 적용되는 꼴)를 최신 단계부터 차례로 통과시킨다. 각 단계는 그 op 뒤로
/// 옮겨지고(같은 값을 다투면 남의 것이 이긴다), op는 그 단계를 되돌린 뒤의 상태 꼴이 되어 아래 단계로 간다.
fn rebase_stack(stack: &mut [Vec<HwpOp>], remote: &[HwpOp]) {
    let mut r = remote.to_vec();
    for inv in stack.iter_mut().rev() {
        // 내 단계를 서버 순서에서 앞선 쪽으로 둔다: 같은 값은 뒤에 바꾼 남의 것이 이긴다(word는 반대로 되돌림이 덮는다).
        let (inv2, r2) = transform_seq(inv, &r, true);
        *inv = inv2;
        r = r2;
    }
}

#[cfg(test)]
mod tests;
