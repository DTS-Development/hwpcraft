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

use std::collections::BTreeSet;

use craft_collab_ot::core::Doc;
use serde_json::{json, Value};

use super::engine::{body_key, SECS};
use super::formats::{format_key_of, Keys, K_PREFIX};
use super::object::{bin_reg, bin_value, inner_key, inner_owner};
use super::session::{state_diff, wire_in, wire_out};
use super::state::{HwpDoc, HwpOp};
use super::story::obj_kinds;
use super::table::{cell_key, cell_prop, Layout};
use crate::model::table::Cell;

/// 저장본 meta 한도(호스트의 collab-meta 한도와 같다).
pub const META_LIMIT: usize = 2 * 1024 * 1024;

/// 한 번에 덮을 수 있는 op·그림 수(조작된 meta 방어).
const MAX_KEYS: usize = 100_000;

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
            if !again.reg.0.contains_key(k) && matches!(op, HwpOp::Reg(_)) {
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
    if c.ops.is_empty() && c.bins.is_empty() {
        return true;
    }
    meta["hidden"] = json!({ "n": c.ops.len() + c.bins.len(), "ops": wire_out(&c.ops), "bins": c.bins });
    if serde_json::to_vec(meta).map_or(true, |b| b.len() > limit) {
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
}

/// meta의 `hidden`을 `st`(저장본으로 연 상태)에 얹는다. 모두 검사한 뒤에만 바꾸고, 맞지 않으면 아무것도
/// 바꾸지 않고 까닭을 돌려준다. `keys`는 연 문서의 열쇠 표.
pub fn overlay(st: &mut HwpDoc, keys: &Keys, hidden: &Value) -> Result<Laid, String> {
    let obj = hidden.as_object().ok_or("hidden이 객체가 아니다")?;
    let raw_ops = match obj.get("ops") {
        None => Vec::new(),
        Some(v) => v.as_array().ok_or("hidden.ops가 배열이 아니다")?.clone(),
    };
    let bins: &[Value] = match obj.get("bins") {
        None => &[],
        Some(v) => v.as_array().ok_or("hidden.bins가 배열이 아니다")?,
    };
    let n = obj.get("n").and_then(Value::as_u64).ok_or("hidden.n이 없다")?;
    let count = raw_ops.len() + bins.len();
    if count > MAX_KEYS || n != count as u64 {
        return Err(format!("hidden 개수가 맞지 않는다({n} / {count})"));
    }
    let ops = wire_in(Value::Array(raw_ops)).ok_or("hidden.ops를 읽지 못했다")?;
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
    // 사본에 얹어 보고, 보이는 자료를 바꾸지 않았는지 본다.
    let mut next = st.clone();
    for op in &ops {
        next.apply(op).map_err(|e| format!("hidden op {}: {e}", op_key(op)))?;
    }
    let reach = Reach::of(st);
    // 서식 내용은 저장본에 없는 열쇠만 더한다(있는 서식은 바꾸지 않는다).
    let kept = |op: &HwpOp| {
        let k = op_key(op);
        match k.strip_prefix(K_PREFIX) {
            Some(_) => !st.reg.0.contains_key(k),
            None => carry(k, st, &next, &reach) || default_cell_prop(k, st, &next, keys),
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
    *st = next;
    Ok(Laid { ops: ops.len(), missing_bins: missing })
}

/// 실어도 되는 열쇠인가: 문서에 닿지 않거나(`reach`), 저장할 때 다시 재는 값이거나, `before`→`after`에서
/// id 목록이 그대로인 행·열 목록(크기 값만 다름)이거나, 행이나 열이 다 지워진 표의 목록.
fn carry(k: &str, before: &HwpDoc, after: &HwpDoc, reach: &Reach) -> bool {
    if !reach.live(k) || settle_key(k) {
        return true;
    }
    let Some(t) = k.strip_prefix("rows:").or_else(|| k.strip_prefix("cols:")) else {
        return false;
    };
    let empty = |pre: &str| after.seq_ids(&format!("{pre}{t}")).is_empty();
    before.seq_ids(k) == after.seq_ids(k) || empty("rows:") || empty("cols:")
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

/// 저장할 때 다시 재는 표 값(넘친 높이·칸 크기·span). 확정 상태가 아직 그 맞춤을 받기 전이면 저장본과 다를 수
/// 있다: 상태 값을 실어 보내면 연 쪽도 다른 쪽과 같은 맞춤을 낸다.
fn settle_key(key: &str) -> bool {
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

/// 숨은 자료로 올 수 있는 열쇠와 op 종류: 개체 값 `o:N`, 표 값 `t:N:이름`, 칸 속성 `c:N.N:이름`(레지스터),
/// 그릇 글 `x:N:이름`, 칸 글 `c:N.N`(글), 행·열 목록 `rows:N`·`cols:N`(목록).
fn key_form(op: &HwpOp) -> bool {
    match op {
        HwpOp::Reg(r) => {
            let k = r.key.as_str();
            if let Some(key) = k.strip_prefix(K_PREFIX) {
                // 서식 열쇠는 값의 해시다: 값과 맞지 않는 열쇠는 받지 않는다.
                return r.value.as_ref().is_some_and(|v| format_key_of(key, v));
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

