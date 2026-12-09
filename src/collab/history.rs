//! 내 편집만 되돌리기(sync 모드).
//!
//! 단계마다 그 편집을 되돌리는 op 열을 쥔다. 남의 편집(받은 op)과 반영 뒤 맞춤(fixup)은 단계가 되지 않고,
//! 쥔 op 열을 그 위로 옮긴다(OT 변환). 그래서 되돌리기는 내 편집만 지우고 남의 편집은 남는다. 같은 값을 남이
//! 뒤에 바꿨으면 그 값은 남의 것이 이긴다(되돌리지 않는다).

use craft_collab_ot::core::transform_seq;

use super::engine::{apply_local, capture};
use super::state::{HwpDoc, HwpOp, IdGen};
use crate::document_core::DocumentCore;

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
            _ => self.undo.push(inverse),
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
        let Some(inv) = self.undo.pop() else {
            return Ok(None);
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
        let Some(again) = self.redo.pop() else {
            return Ok(None);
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
