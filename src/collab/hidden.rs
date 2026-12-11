//! 저장본에 담기지 않는 숨은 자료를 meta로 넘긴다(wordcraft `crates/collab/src/hidden.rs`와 같은 방식).
//!
//! 저장본(HWP·HWPX)은 보이는 문서라서 확정 상태의 일부가 빠진다: 합쳐 덮인 칸의 글·속성, 지운 행·열의 칸,
//! 지운 개체의 값과 그릇 글, 쓰지 않는 그림 자료. 이 값은 되돌리기·칸 나누기로 다시 드러날 수 있어서, 저장본만
//! 연 참가자는 그때 다른 쪽과 갈라진다. 그래서 저장할 때 확정 상태와 저장본으로 다시 만든 상태의 차이를
//! meta `hidden`에 싣고([`collect`]·[`attach`]), 들어올 때 모두 검사한 뒤에만 상태에 얹는다([`overlay`]).
//!
//! - 싣는 것은 문서에 닿지 않는 열쇠([`Reach`])와, 문서에 닿지만 저장할 때 다시 재는 값(표 바깥 크기, 칸
//!   `w·h·span·extra`), 행·열 목록의 크기 값(id 목록은 같음), 행이나 열이 다 지워진 표의 남은 목록뿐이다.
//!   그 밖에 다른 열쇠는 싣지 않고 `skipped`로 알린다(저장은 보이는 문서로 그대로 한다).
//! - 그림 바이트는 싣지 않는다. `bin:<해시>` 열쇠만 `bins`에 적고, 들어올 때 저장본 안의 같은 해시 그림에서
//!   값을 만든다. 저장본에도 없으면 싣지 못한다(그 그림은 되돌리기로 살리지 못하는 한계).
//! - 덮을 때는 형식·개수·열쇠 꼴·op 종류를 보고, 사본에 적용해 보고, 보이는 자료를 바꾸지 않는지 다시 본다.
//!   하나라도 맞지 않으면 아무것도 바꾸지 않는다.
//! - 저장본이 담지 못한 보이는 차이(HWPX가 잃는 서식·누름틀 깊이 등)는 `show`에 싣는다(word의 patch와 같은
//!   생각). 받는 쪽은 숨은 자료를 얹은 상태 사본에 `show`를 다 적용해 본 뒤에만 문서에도 반영한다
//!   (`session::open_with`). 저장 쪽은 같은 길을 버릴 사본으로 끝까지 돌려 확정 상태가 될 때만 싣는다.
//! - 형식 번호 `v`는 word와 같은 2다. 번호가 없거나 다른 hidden은 얹지 않는다(hwp hidden은 게시된 적이 없다).
//!   `n`은 `ops`·`bins`·`show`를 다 센다: `show`를 모르는 참가자는 개수가 맞지 않아 hidden 전체를 버린다.

use std::collections::BTreeSet;

use craft_collab_ot::core::Doc;
use serde_json::{json, Value};

use super::engine::{body_key, used_keys, SECS};
use super::formats::{format_key_of, Keys, K_PREFIX, STY_PREFIX};
use super::object::{bin_reg, bin_value, inner_key, inner_owner};
use super::section::SEC_PREFIX;
use super::session::{state_diff, wire_in, wire_out};
use super::state::{HwpDoc, HwpOp};
use super::story::{obj_ids, obj_kinds};
use super::session::room_id;
use craft_collab_ot::seq::SeqOp;
use super::table::{cell_key, cell_prop, Layout, MAX_CELLS};
use crate::model::table::Cell;

/// 저장본 meta 한도(호스트의 collab-meta 한도와 같다).
pub const META_LIMIT: usize = 2 * 1024 * 1024;

/// `show` 하나가 보이는 표에 더할 수 있는 칸 수 합의 상한(표 하나의 상한 [`MAX_CELLS`]와 같다). 숨은 표의 칸은
/// 문서에 닿지 않으니 세지 않는다. 저장 쪽([`super::session::id_table`])도 같은 상한을 넘으면 숨은 자료를 싣지
/// 않는다(저장은 되는데 열 때만 실패하지 않게).
pub const MAX_SHOW_CELLS: usize = MAX_CELLS;

#[cfg(test)]
thread_local! {
    /// 시험이 작은 표로 상한을 넘겨 보도록 낮추는 값.
    pub static SHOW_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_SHOW_CELLS) };
}

pub(crate) fn max_show() -> usize {
    #[cfg(test)]
    return SHOW_CAP.with(|c| c.get());
    #[cfg(not(test))]
    MAX_SHOW_CELLS
}

/// `show`가 `before`(숨은 자료까지 얹은 상태)를 `after`로 바꿀 때 보이는 표가 늘어난 칸 수의 합. 행·열 넣기뿐
/// 아니라 숨은 표를 본문에 다시 넣어 드러내는 것도 센다(드러난 표는 칸 전부). 표마다 늘어난 몫만 더한다(줄어든
/// 표로 상쇄하지 않는다). 행·열 목록이나 개체 넣기가 없으면 표가 늘지 않으니 문서를 걷지 않는다.
pub(crate) fn show_growth(before: &HwpDoc, after: &HwpDoc, show: &[HwpOp]) -> usize {
    let may_grow = show.iter().any(|op| match op {
        HwpOp::Seq(s) => s.key.starts_with("rows:") || s.key.starts_with("cols:"),
        HwpOp::Text(t) => !obj_ids(&t.delta).is_empty(),
        HwpOp::Reg(_) => false,
    });
    if !may_grow {
        return 0;
    }
    let len = |d: &HwpDoc, k: String| d.seqs.get(&k).map_or(0, |s| s.0.len());
    let cells = |d: &HwpDoc, t: u64| len(d, format!("rows:{t}")).saturating_mul(len(d, format!("cols:{t}")));
    let was = Reach::of(before).tables;
    Reach::of(after)
        .tables
        .into_iter()
        .map(|t| cells(after, t).saturating_sub(if was.contains(&t) { cells(before, t) } else { 0 }))
        .fold(0, usize::saturating_add)
}

/// 한 번에 덮을 수 있는 op·그림 수(조작된 meta 방어).
const MAX_KEYS: usize = 100_000;

/// hidden 형식 번호(word와 같다).
const VERSION: u64 = 2;

/// 저장할 때 모은 숨은 자료.
#[derive(Debug, Default)]
pub struct Carried {
    /// 저장본을 다시 연 상태를 확정 상태로 바꾸는 op(숨은 열쇠만).
    pub ops: Vec<HwpOp>,
    /// 저장본 안에 바이트가 있는 그림 자료 열쇠(`bin:<해시>`).
    pub bins: Vec<String>,
    /// 실을 수 없어 뺀 열쇠: 문서에 닿는데 저장본과 다른 것.
    pub skipped: Vec<String>,
    /// 저장본에 바이트가 없어 싣지 못한 그림 자료(되돌리기로 그 그림을 살리지 못하는 알려진 한계).
    pub lost_bins: Vec<String>,
    /// 보이는 차이: 숨은 자료를 얹은 상태를 확정 상태로 바꾸는 나머지 op(`skipped` 열쇠). 받는 쪽은 문서에도
    /// 반영한다. 저장 쪽이 확인하지 못하면 비운다.
    pub show: Vec<HwpOp>,
}

/// 알려진 한계 경고(저장본에 없는 그림 자료)의 머리말.
pub const LOST_BINS: &str = "저장본에 바이트가 없는 그림 자료";

/// `again`(저장본을 id 표로 다시 연 상태)과 `live`(확정 상태)의 차이에서 실을 것을 고른다. `keys`는 저장본
/// 문서의 열쇠 표(그림 자료가 저장본에 있는지 본다).
pub fn collect(again: &HwpDoc, live: &HwpDoc, keys: &Keys) -> Carried {
    let reach = Reach::of(live);
    let mut c = Carried::default();
    let mut skipped = BTreeSet::new();
    let mut bins = BTreeSet::new();
    let mut lost = BTreeSet::new();
    for op in state_diff(again, live) {
        let k = op_key(&op);
        if k.starts_with(K_PREFIX) {
            // 서식 내용은 저장본 서식표에 없는 것(숨은 글만 쓰는 것)만 싣는다. 같은 열쇠는 같은 값이다.
            // 저장본 서식표에만 있는 것(미확정 편집이 남긴 모양 등)은 지우기를 싣는다: 연 쪽이 그 `k:`를 가지면
            // 같은 서식을 쓸 때 남도 가진 줄 알고 서식 내용을 보내지 않는다.
            if matches!(op, HwpOp::Reg(_)) && (!again.reg.0.contains_key(k) || !live.reg.0.contains_key(k)) {
                c.ops.push(op);
            }
            continue;
        }
        if let Some(hash) = k.strip_prefix("bin:") {
            if keys.find_bin(&format!("bin.{hash}")).is_some() {
                bins.insert(k.to_string());
            } else {
                lost.insert(k.to_string());
            }
            continue;
        }
        if carry(k, again, live, &reach) {
            c.ops.push(op);
        } else if default_cell_prop(k, again, live, keys) {
            c.ops.push(op);
        } else {
            skipped.insert(k.to_string());
        }
    }
    c.bins = bins.into_iter().collect();
    c.skipped = skipped.into_iter().collect();
    c.lost_bins = lost.into_iter().collect();
    c
}

/// `meta`에 숨은 자료를 싣는다. 실을 것이 없으면 그대로 참. 실은 meta가 `limit` 바이트를 넘으면 싣지 않고
/// 거짓(그 참가자는 숨은 자료 없이 들어온다).
pub fn attach(meta: &mut Value, c: &Carried, limit: usize) -> bool {
    if c.ops.is_empty() && c.bins.is_empty() && c.show.is_empty() {
        return true;
    }
    let n = c.ops.len() + c.bins.len() + c.show.len();
    let mut h = json!({ "v": VERSION, "n": n, "ops": wire_out(&c.ops), "bins": c.bins });
    if !c.show.is_empty() {
        h["show"] = wire_out(&c.show);
    }
    meta["hidden"] = h;
    // 한도가 없으면(저장 쪽이 얹어 보는 사본) 크기를 재지 않는다.
    if limit != usize::MAX && serde_json::to_vec(meta).map_or(true, |b| b.len() > limit) {
        if let Some(o) = meta.as_object_mut() {
            o.remove("hidden");
        }
        return false;
    }
    true
}

/// 얹은 결과.
#[derive(Debug, PartialEq)]
pub struct Laid {
    pub ops: usize,
    /// 저장본에서 찾지 못해 얹지 못한 그림 자료 수.
    pub missing_bins: usize,
    /// 문서에도 반영할 보이는 차이(상태 사본에서 검사를 마친 것). 상태에는 아직 얹지 않았다.
    pub show: Vec<HwpOp>,
}

/// meta의 `hidden`을 `st`(저장본으로 연 상태)에 얹는다. 모두 검사한 뒤에만 바꾸고, 맞지 않으면 아무것도
/// 바꾸지 않고 까닭을 돌려준다. `keys`는 연 문서의 열쇠 표. 보이는 차이(`show`)는 얹은 상태의 사본에 적용해
/// 검사만 하고 돌려준다: 호출하는 쪽이 상태와 문서에 함께 반영한다.
pub fn overlay(st: &mut HwpDoc, keys: &Keys, hidden: &Value) -> Result<Laid, String> {
    let obj = hidden.as_object().ok_or("hidden이 객체가 아니다")?;
    if obj.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return Err(format!("hidden 형식 번호가 {VERSION}이 아니다"));
    }
    let raw_ops = match obj.get("ops") {
        None => Vec::new(),
        Some(v) => v.as_array().ok_or("hidden.ops가 배열이 아니다")?.clone(),
    };
    let bins: &[Value] = match obj.get("bins") {
        None => &[],
        Some(v) => v.as_array().ok_or("hidden.bins가 배열이 아니다")?,
    };
    let raw_show = match obj.get("show") {
        None => Vec::new(),
        Some(v) => v.as_array().ok_or("hidden.show가 배열이 아니다")?.clone(),
    };
    let n = obj.get("n").and_then(Value::as_u64).ok_or("hidden.n이 없다")?;
    let count = raw_ops.len() + bins.len() + raw_show.len();
    if count > MAX_KEYS || n != count as u64 {
        return Err(format!("hidden 개수가 맞지 않는다({n} / {count})"));
    }
    let ops = wire_in(Value::Array(raw_ops)).ok_or("hidden.ops를 읽지 못했다")?;
    let show = wire_in(Value::Array(raw_show)).ok_or("hidden.show를 읽지 못했다")?;
    if let Some(op) = show.iter().find(|op| !show_form(op)) {
        return Err(format!("hidden.show 열쇠 꼴: {}", op_key(op)));
    }
    for op in &ops {
        if !key_form(op) {
            return Err(format!("hidden 열쇠 꼴: {}", op_key(op)));
        }
    }
    let mut bin_keys = BTreeSet::new();
    for b in bins {
        let k = b
            .as_str()
            .filter(|k| k.strip_prefix("bin:").is_some_and(|h| !h.is_empty() && h.bytes().all(|c| c.is_ascii_hexdigit())))
            .ok_or_else(|| format!("hidden.bins 열쇠 꼴: {b}"))?;
        if !bin_keys.insert(k.to_string()) {
            return Err(format!("hidden.bins에 같은 열쇠가 두 번: {k}"));
        }
    }
    // 숨은 자료와 보이는 차이는 확정 상태의 id만 쓴다(방 id): 큰 id는 연 쪽의 임대 청(minFrom)을 막는다.
    for op in ops.iter().chain(&show) {
        let far = match op {
            HwpOp::Seq(s) => match &s.op {
                SeqOp::Ins { id, .. } => !room_id(*id),
                _ => false,
            },
            HwpOp::Text(t) => obj_ids(&t.delta).into_iter().any(|id| !room_id(id)),
            HwpOp::Reg(_) => false,
        };
        if far {
            return Err(format!("hidden이 방 밖 id를 쓴다: {}", op_key(op)));
        }
    }
    // 받은 묶음의 칸 수 상한(`MAX_GROW_CELLS`)은 걸지 않는다: 저장본은 상한보다 큰 표를 지운 상태도 싣는다. 표 하나의
    // 크기 상한(`check_size`)은 얹은 뒤 아래에서 본다.
    // 사본에 얹어 보고, 보이는 자료를 바꾸지 않았는지 본다.
    let mut next = st.clone();
    for op in &ops {
        next.apply(op).map_err(|e| format!("hidden op {}: {e}", op_key(op)))?;
    }
    let reach = Reach::of(st);
    // 서식 내용은 저장본에 없는 열쇠만 더하거나 있는 열쇠를 지운다(있는 서식 값은 바꾸지 않는다).
    let kept = |op: &HwpOp| {
        let k = op_key(op);
        match (k.strip_prefix(K_PREFIX), op) {
            (Some(_), HwpOp::Reg(r)) if r.value.is_none() => st.reg.0.contains_key(k),
            (Some(_), _) => !st.reg.0.contains_key(k),
            (None, _) => carry(k, st, &next, &reach) || default_cell_prop(k, st, &next, keys),
        }
    };
    if let Some(op) = ops.iter().find(|op| !kept(op)) {
        return Err(format!("hidden이 보이는 자료를 바꾼다: {}", op_key(op)));
    }
    if Reach::of(&next).objs != reach.objs {
        return Err("hidden이 보이는 개체를 바꾼다".into());
    }
    let touched: BTreeSet<&str> = ops.iter().map(op_key).collect();
    for k in touched.iter().filter(|k| k.starts_with("rows:") || k.starts_with("cols:")) {
        // 받은 op와 같은 표 크기 상한: 숨은 표도 show·되돌리기로 문서에 나올 수 있다.
        crate::collab::table::check_size(&next, k)?;
        let ids = next.seq_ids(k);
        if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return Err(format!("hidden이 {k}에 같은 id를 두 번 넣는다"));
        }
    }
    let mut missing = 0;
    for k in &bin_keys {
        if next.reg.0.contains_key(k.as_str()) {
            continue;
        }
        let hash = &k["bin:".len()..];
        match keys.find_bin(&format!("bin.{hash}")).and_then(|id| bin_value(keys, id)) {
            Some(v) => {
                next.reg.0.insert(bin_reg(&format!("bin.{hash}")), v);
            }
            None => missing += 1,
        }
    }
    // 지운 서식은 show까지 반영한 뒤 아무 데서도 쓰지 않아야 한다(쓰는 서식 내용을 지우면 받는 쪽이 풀지 못한다).
    // HWPX가 서식 값을 잃은 저장본은 글이 저장본에만 있는 서식을 쓰고, show가 그 글을 확정 상태의 서식으로 고친다.
    let dropped: BTreeSet<&str> = ops
        .iter()
        .filter_map(|op| match op {
            HwpOp::Reg(r) if r.value.is_none() => r.key.strip_prefix(K_PREFIX),
            _ => None,
        })
        .collect();
    check_show(&next, keys, &show, &dropped)?;
    *st = next;
    Ok(Laid { ops: ops.len(), missing_bins: missing, show })
}

/// 보이는 차이를 숨은 자료를 얹은 상태 사본에 적용해 보고, 글이 쓰는 서식 열쇠가 다 풀리는지 본다(문서에 반영하다
/// 서식을 찾지 못해 멈추지 않게). 숨은 자료가 지운 서식(`dropped`)은 반영한 뒤 아무 데서도 쓰지 않아야 하고, 문서
/// 서식표에 남아 있어도 풀린 것으로 치지 않는다.
fn check_show(st: &HwpDoc, keys: &Keys, show: &[HwpOp], dropped: &BTreeSet<&str>) -> Result<(), String> {
    let next = if show.is_empty() {
        None
    } else {
        let mut next = st.clone();
        for op in show {
            next.apply(op).map_err(|e| format!("hidden.show op {}: {e}", op_key(op)))?;
        }
        Some(next)
    };
    let after = next.as_ref().unwrap_or(st);
    // 표 하나의 크기 상한: 숨은 자료와 같다(받은 변경의 한 번에 키우는 칸 수 상한은 걸지 않는다).
    let grown: BTreeSet<&str> =
        show.iter().map(op_key).filter(|k| k.starts_with("rows:") || k.starts_with("cols:")).collect();
    for k in grown {
        crate::collab::table::check_size(after, k)?;
    }
    // 보이는 표를 키우는 칸 수 합의 상한(숨은 표는 세지 않는다). 저장 쪽도 같은 상한으로 싣지 않는다.
    let added = show_growth(st, after, show);
    if added > max_show() {
        return Err(format!("hidden.show가 보이는 표를 너무 키운다(칸 {added}개)"));
    }
    if let Some(k) = in_use(after, dropped) {
        return Err(format!("hidden이 쓰는 서식 {k}를 지운다"));
    }
    for op in show {
        let HwpOp::Text(t) = op else { continue };
        for k in used_keys(&t.delta) {
            let held = after.reg.0.contains_key(&format!("{K_PREFIX}{k}"));
            if !held && (dropped.contains(k.as_str()) || keys.lookup(&k).is_none()) {
                return Err(format!("hidden.show가 없는 서식 {k}를 쓴다"));
            }
        }
    }
    Ok(())
}

/// 실어도 되는 열쇠인가: 문서에 닿지 않거나(`reach`), `before`→`after`에서 id 목록이 그대로인 행·열 목록(크기
/// 값만 다름)이거나, 행이나 열이 다 지워진 표(저장본에서도 빈 표)의 목록. 저장할 때 다시 재는 보이는 값
/// ([`settle_key`])은 여기 들지 않는다: 보이는 차이(`show`)로 문서에도 반영해야 연 쪽 문서가 남과 같아진다
/// (HWPX는 칸 추가 바이트를 다르게 적는다).
fn carry(k: &str, before: &HwpDoc, after: &HwpDoc, reach: &Reach) -> bool {
    if !reach.live(k) {
        return true;
    }
    let Some(t) = k.strip_prefix("rows:").or_else(|| k.strip_prefix("cols:")) else {
        return false;
    };
    // 행이나 열이 다 지워진 표는 문서에 담기지 않아 저장본에서도 행·열이 없다. 그때만 목록을 싣는다(보이는 표를
    // 비우며 목록을 바꾸지 못하게).
    let empty = |d: &HwpDoc, pre: &str| d.seq_ids(&format!("{pre}{t}")).is_empty();
    let gone = |d: &HwpDoc| empty(d, "rows:") || empty(d, "cols:");
    before.seq_ids(k) == after.seq_ids(k) || (gone(after) && gone(before))
}

/// 확정 상태에 없는(기본값으로 보는) 칸 속성을 저장본이 기본값 그대로 적은 경우. 동시 행·열 넣기가 만난 칸은
/// 속성 열쇠 없이 기본값으로 그려지는데, 저장본을 다시 열면 같은 값이 열쇠로 생긴다. 지우기를 실어 보내야 늦게
/// 온 사람의 상태가 남과 같아진다(보이는 문서는 같다).
fn default_cell_prop(k: &str, again: &HwpDoc, live: &HwpDoc, keys: &Keys) -> bool {
    let Some((_, name)) = k.strip_prefix("c:").and_then(|r| r.split_once(':')) else {
        return false;
    };
    !live.reg.0.contains_key(k)
        && again.reg.0.get(k) == Some(&cell_prop(&Cell::default(), name, keys))
}

/// 저장할 때 다시 재는 표 값(넘친 높이·칸 크기·span·추가 바이트). 확정 상태가 아직 그 맞춤을 받기 전이면 저장본과
/// 다를 수 있다. 보이는 차이로 상태 값을 문서에 반영하면 연 쪽도 다른 쪽과 같은 맞춤을 낸다. 반영 뒤 다시 잡을 때
/// 파일에서 읽은 칸 줄 배치 때문에 이 값만 다를 수 있어(알려진 편차) 그 확인에서는 뺀다.
pub(crate) fn settle_key(key: &str) -> bool {
    (key.starts_with("t:") && key.ends_with(":obj"))
        || (key.starts_with("c:") && [":w", ":h", ":span", ":extra"].iter().any(|s| key.ends_with(s)))
}

pub(crate) fn op_key(op: &HwpOp) -> &str {
    match op {
        HwpOp::Text(t) => &t.key,
        HwpOp::Reg(r) => &r.key,
        HwpOp::Seq(s) => &s.key,
    }
}

/// 앞 0·부호·공백 없는 십진수.
fn num(s: &str) -> bool {
    !s.is_empty() && (s.len() == 1 || !s.starts_with('0')) && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

/// 이름(`tb`·`cap`·`g0.tb`·`span` …).
fn name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

fn cell(s: &str) -> bool {
    s.split_once('.').is_some_and(|(r, c)| num(r) && num(c))
}

/// `keys` 중 상태 `st`가 쓰는 것(글 속성, 레지스터 값 속 열쇠 이름). 없으면 `None`.
fn in_use<'a>(st: &HwpDoc, keys: &BTreeSet<&'a str>) -> Option<&'a str> {
    fn walk<'a>(v: &Value, keys: &BTreeSet<&'a str>) -> Option<&'a str> {
        match v {
            Value::String(s) => keys.get(s.as_str()).copied(),
            Value::Array(a) => a.iter().find_map(|x| walk(x, keys)),
            Value::Object(o) => o.values().find_map(|x| walk(x, keys)),
            _ => None,
        }
    }
    if keys.is_empty() {
        return None;
    }
    st.text
        .0
        .values()
        .find_map(|t| used_keys(t).into_iter().find_map(|k| keys.get(k.as_str()).copied()))
        .or_else(|| st.reg.0.values().find_map(|v| walk(v, keys)))
}

/// 숨은 자료로 올 수 있는 열쇠와 op 종류: 개체 값 `o:N`, 표 값 `t:N:이름`, 칸 속성 `c:N.N:이름`(레지스터),
/// 그릇 글 `x:N:이름`, 칸 글 `c:N.N`(글), 행·열 목록 `rows:N`·`cols:N`(목록).
fn key_form(op: &HwpOp) -> bool {
    match op {
        HwpOp::Reg(r) => {
            let k = r.key.as_str();
            if let Some(key) = k.strip_prefix(K_PREFIX) {
                // 서식 열쇠는 값의 해시다: 값과 맞지 않는 열쇠는 받지 않는다. 지우기는 해시 꼴만 본다.
                return match &r.value {
                    Some(v) => format_key_of(key, v),
                    None => key.split_once('.').is_some_and(|(kind, h)| {
                        !kind.is_empty() && kind.len() <= 8 && h.len() == 32 && h.bytes().all(|c| c.is_ascii_hexdigit())
                    }),
                };
            }
            k.strip_prefix("o:").is_some_and(num)
                || k.strip_prefix("t:").and_then(|r| r.split_once(':')).is_some_and(|(t, n)| num(t) && name(n))
                || k.strip_prefix("c:").and_then(|r| r.split_once(':')).is_some_and(|(c, n)| cell(c) && name(n))
        }
        HwpOp::Text(t) => {
            let k = t.key.as_str();
            k.strip_prefix("x:").and_then(|r| r.split_once(':')).is_some_and(|(o, n)| num(o) && name(n))
                || k.strip_prefix("c:").is_some_and(cell)
        }
        HwpOp::Seq(s) => {
            let k = s.key.as_str();
            k.strip_prefix("rows:").or_else(|| k.strip_prefix("cols:")).is_some_and(num)
        }
    }
}

/// 보이는 차이로 올 수 있는 열쇠: 숨은 자료 꼴에 더해 본문 글 `s:N`, 구역 값 `sec:N:이름`, 스타일 `sty:이름`.
/// 서식 내용(`k:`)은 값 해시를 보는 `ops`로만 오고, 그림 자료(`bin:`)는 싣지 않으며, 구역 목록은 바꾸지 못한다.
fn show_form(op: &HwpOp) -> bool {
    match op {
        HwpOp::Reg(r) => {
            let k = r.key.as_str();
            if k.starts_with(K_PREFIX) {
                return false;
            }
            k.strip_prefix(SEC_PREFIX).and_then(|r| r.split_once(':')).is_some_and(|(s, n)| num(s) && name(n))
                || k.strip_prefix(STY_PREFIX).is_some_and(|n| !n.is_empty() && n.len() <= 256)
                || key_form(op)
        }
        HwpOp::Text(t) => t.key.strip_prefix("s:").is_some_and(num) || key_form(op),
        HwpOp::Seq(_) => key_form(op),
    }
}

/// 구역 본문에서 닿는 개체·표·칸. 문서에 보이는 자료와 숨은 자료를 가른다.
struct Reach {
    objs: BTreeSet<u64>,
    tables: BTreeSet<u64>,
    cells: BTreeSet<String>,
}

impl Reach {
    fn of(st: &HwpDoc) -> Reach {
        let mut r = Reach { objs: BTreeSet::new(), tables: BTreeSet::new(), cells: BTreeSet::new() };
        let mut todo: Vec<String> = st.seq_ids(SECS).into_iter().map(body_key).collect();
        while let Some(key) = todo.pop() {
            for (id, kind) in obj_kinds(&st.story(&key)) {
                if !r.objs.insert(id) {
                    continue;
                }
                let pre = inner_key(id, "");
                // 열쇠가 정렬돼 있으니 접두 구간만 돈다.
                todo.extend(st.text.0.range(pre.clone()..).map(|(k, _)| k).take_while(|k| k.starts_with(&pre)).cloned());
                if kind == "tbl" {
                    r.tables.insert(id);
                    let lay = Layout::of(st, id);
                    for &(y, x, _, _) in &lay.anchors {
                        let k = cell_key(lay.rows[y], lay.cols[x]);
                        todo.push(k.clone());
                        r.cells.insert(k);
                    }
                }
            }
        }
        r
    }

    /// 열쇠가 문서에 닿는가. 그림 자료(`bin:`, 내용이 이름)는 숨은 자료로 본다. 모르는 꼴은 닿는다고 본다.
    fn live(&self, key: &str) -> bool {
        let id = |s: &str| s.split(':').next().and_then(|n| n.parse::<u64>().ok());
        if key.starts_with("bin:") {
            return false;
        }
        if let Some(rest) = key.strip_prefix("o:") {
            return id(rest).is_none_or(|id| self.objs.contains(&id));
        }
        if key.starts_with("x:") {
            return inner_owner(key).is_none_or(|id| self.objs.contains(&id));
        }
        for pre in ["t:", "rows:", "cols:"] {
            if let Some(rest) = key.strip_prefix(pre) {
                return id(rest).is_none_or(|id| self.tables.contains(&id));
            }
        }
        if let Some(rest) = key.strip_prefix("c:") {
            let cell = rest.split(':').next().unwrap_or_default();
            return self.cells.contains(&format!("c:{cell}"));
        }
        true
    }
}

