//! 표 동기화 (d단계).
//!
//! 표는 스토리 안의 개체 embed(`{"o":표 id,"k":"tbl"}`)이고 속은 구조로 싣는다(통째 LWW 금지).
//! - 행·열 목록 `rows:<표>`·`cols:<표>`(seq, 행·열 id). 칸 = (행 id, 열 id).
//! - 칸 글 스토리 `c:<행>.<열>`(앵커 칸만), 칸 속성 레지스터 `c:<행>.<열>:<이름>`(이름마다 LWW).
//! - 표 속성 레지스터 `t:<표>:<이름>`(`p` 값 묶음, `obj` 개체 공통 속성, `z` 영역, `cap` 캡션 모양).
//!   캡션 글은 다른 개체 그릇처럼 스토리 `x:<표>:cap`.
//!
//! 병합은 앵커 칸의 `span`(행 수, 열 수)이라 동시 행·열 삽입·삭제에도 표는 늘 직사각형이다. 실제 배치는
//! [`Layout::of`]가 정한다: 행 우선으로 돌며 아직 덮이지 않은 자리가 앵커가 되고, span은 표 밖이나 이미
//! 덮인 자리 앞에서 자른다. 투영(상태 → 문서)과 잡기(문서 → 상태)가 이 배치 하나를 같이 쓴다.

use base64::Engine as _;
use craft_collab_ot::reg::RegOp;
use craft_collab_ot::seq::SeqOp;
use craft_collab_ot::text::Delta;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::engine::{erase_ids, story_diff, used_keys};
use super::formats::{ensure_key, Keys, Tbl};
use super::object::{
    capture_object, container_lists, containers, inner_key, make, story_bins,
};
use super::reconcile::reconcile;
use super::state::{text_op, HwpDoc, HwpOp, IdGen, KeyedSeq};
use super::story::{obj_ids, obj_kinds, obj_order, paras_to_delta};
use crate::model::control::Control;
use crate::model::paragraph::Paragraph;
use crate::model::raw_provenance::record_digest;
use crate::model::shape::Caption;
use crate::model::table::{Cell, Table, TableZone};
use crate::parser::control::{parse_caption, parse_common_obj_attr};
use crate::parser::record::Record;
use crate::serializer::control::{
    cell_list_tail, serialize_caption, table_ctrl_data, table_record_attr,
};
use crate::serializer::record_writer::write_records;
use std::collections::{BTreeSet, HashMap};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// 속성이 없는 칸(동시 행·열 삽입이 만난 자리)의 너비·높이를 같은 열·행에서 못 찾을 때.
pub const DEFAULT_SIZE: u32 = 1000;

pub fn rows_key(t: u64) -> String {
    format!("rows:{t}")
}
pub fn cols_key(t: u64) -> String {
    format!("cols:{t}")
}
pub fn cell_key(r: u64, c: u64) -> String {
    format!("c:{r}.{c}")
}
pub fn cell_reg(r: u64, c: u64, name: &str) -> String {
    format!("c:{r}.{c}:{name}")
}
pub fn table_reg(t: u64, name: &str) -> String {
    format!("t:{t}:{name}")
}

fn get<T: DeserializeOwned>(v: &Value) -> Result<T, String> {
    serde_json::from_value(v.clone()).map_err(|e| format!("표 속성 값 {v}: {e}"))
}

// ───────────────────────────── 칸 속성 ─────────────────────────────

/// 칸 속성 이름. `span`=[행 수, 열 수], `bf`=테두리/배경 열쇠.
pub const CELL_PROPS: [&str; 13] = [
    "span", "w", "h", "pad", "bf", "lhw", "dir", "wrap", "va", "inm", "hdr", "extra", "field",
];

pub fn cell_prop(c: &Cell, name: &str, keys: &Keys) -> Value {
    match name {
        "span" => json!([c.row_span, c.col_span]),
        "w" => json!(c.width),
        "h" => json!(c.height),
        "pad" => json!([
            c.padding.left,
            c.padding.right,
            c.padding.top,
            c.padding.bottom
        ]),
        "bf" => keys.ref1(Tbl::Border, c.border_fill_id),
        // 폭 참조·추가 바이트는 저장본이 쓰는 값(새 칸은 저장할 때 채운다).
        "lhw" => json!(cell_list_tail(c).0),
        "dir" => json!(c.text_direction),
        "wrap" => json!(c.line_wrap),
        "va" => json!(c.vertical_align),
        "inm" => json!(c.apply_inner_margin),
        "hdr" => json!(c.is_header),
        "extra" => json!(B64.encode(cell_list_tail(c).1)),
        "field" => json!(c.field_name),
        _ => Value::Null,
    }
}

/// 칸 속성을 문서 칸에 쓴다. `bf`는 부른 쪽이 이 문서 번호(`bf_id`)로 바꿔 준다.
pub fn set_cell_prop(c: &mut Cell, name: &str, v: &Value, bf_id: u16) -> Result<(), String> {
    match name {
        "span" => {
            let [rs, cs]: [u16; 2] = get(v)?;
            c.row_span = rs.max(1);
            c.col_span = cs.max(1);
        }
        "w" => c.width = get(v)?,
        "h" => c.height = get(v)?,
        "pad" => {
            let [l, r, t, b]: [i16; 4] = get(v)?;
            c.padding.left = l;
            c.padding.right = r;
            c.padding.top = t;
            c.padding.bottom = b;
        }
        "bf" => c.border_fill_id = bf_id,
        "lhw" => c.list_header_width_ref = get(v)?,
        "dir" => c.text_direction = get(v)?,
        "wrap" => c.line_wrap = get(v)?,
        "va" => c.vertical_align = get(v)?,
        "inm" => c.apply_inner_margin = get(v)?,
        "hdr" => c.is_header = get(v)?,
        "extra" => {
            c.raw_list_extra = B64
                .decode(v.as_str().unwrap_or_default())
                .map_err(|e| e.to_string())?
        }
        "field" => c.field_name = get(v)?,
        _ => return Err(format!("모르는 칸 속성 {name}")),
    }
    Ok(())
}

// ───────────────────────────── 표 속성 ─────────────────────────────

/// 표 속성 이름: `p` 값 묶음, `obj` 개체 공통 속성(저장본 CTRL_HEADER 자료), `z` 영역.
/// `attr`·바깥 여백은 파서처럼 `obj`에서 나오므로 따로 싣지 않는다.
pub const TABLE_PROPS: [&str; 4] = ["p", "obj", "z", "cap"];

pub fn table_prop(t: &Table, name: &str, keys: &Keys) -> Value {
    match name {
        "p" => json!({
            "sp": t.cell_spacing,
            "pad": [t.padding.left, t.padding.right, t.padding.top, t.padding.bottom],
            "bf": keys.ref1(Tbl::Border, t.border_fill_id),
            "pb": t.page_break,
            "rh": t.repeat_header,
            "ra": table_record_attr(t),
            "rx": B64.encode(&t.raw_table_record_extra),
        }),
        "obj" => json!({
            "rec": B64.encode(table_ctrl_data(t)),
        }),
        "z" => Value::Array(
            t.zones
                .iter()
                .map(|z| {
                    json!([
                        z.start_col,
                        z.start_row,
                        z.end_col,
                        z.end_row,
                        keys.ref1(Tbl::Border, z.border_fill_id)
                    ])
                })
                .collect(),
        ),
        // 캡션 모양(LIST_HEADER 레코드, 문단은 빈 것 하나). 캡션이 없으면 null.
        "cap" => match &t.caption {
            None => Value::Null,
            Some(c) => {
                let c = Caption {
                    paragraphs: vec![Paragraph::new_empty()],
                    ..c.clone()
                };
                let mut records = Vec::new();
                serialize_caption(&c, 0, &mut records);
                json!({ "rec": B64.encode(write_records(&records)) })
            }
        },
        _ => Value::Null,
    }
}

/// 표 속성을 문서 표에 쓴다. 값 안의 테두리 열쇠는 `bf_id`로 이 문서 번호로 바꾼다.
pub fn set_table_prop(
    t: &mut Table,
    name: &str,
    v: &Value,
    bf_id: &mut dyn FnMut(&Value) -> Result<u16, String>,
) -> Result<(), String> {
    match name {
        "p" => {
            t.cell_spacing = get(&v["sp"])?;
            let [l, r, tp, b]: [i16; 4] = get(&v["pad"])?;
            t.padding.left = l;
            t.padding.right = r;
            t.padding.top = tp;
            t.padding.bottom = b;
            t.border_fill_id = bf_id(&v["bf"])?;
            t.page_break = get(&v["pb"])?;
            t.repeat_header = get(&v["rh"])?;
            t.raw_table_record_attr = get(&v["ra"])?;
            t.raw_table_record_extra = B64
                .decode(v["rx"].as_str().unwrap_or_default())
                .map_err(|e| e.to_string())?;
        }
        "obj" => {
            let rec = B64
                .decode(v["rec"].as_str().unwrap_or_default())
                .map_err(|e| e.to_string())?;
            // 파서(parse_table_control)와 같이 풀고, 원본 자료는 봉인해 둔다(뒤 편집이 `common`을
            // 바꾸면 저장 때 원본 대신 새로 짠다).
            t.common = parse_common_obj_attr(&rec);
            t.attr = t.common.attr;
            if rec.len() >= 32 {
                let at = |i: usize| i16::from_le_bytes([rec[i], rec[i + 1]]);
                t.outer_margin_left = at(24);
                t.outer_margin_right = at(26);
                t.outer_margin_top = at(28);
                t.outer_margin_bottom = at(30);
            }
            t.raw_ctrl_seal = Some(record_digest(&t.common));
            t.raw_ctrl_data = rec;
        }
        "z" => {
            let zs: Vec<Value> = get(v)?;
            t.zones = zs
                .iter()
                .map(|z| {
                    Ok(TableZone {
                        start_col: get(&z[0])?,
                        start_row: get(&z[1])?,
                        end_col: get(&z[2])?,
                        end_row: get(&z[3])?,
                        border_fill_id: bf_id(&z[4])?,
                    })
                })
                .collect::<Result<_, String>>()?;
        }
        "cap" => {
            if v.is_null() {
                t.caption = None;
            } else {
                let rec = B64
                    .decode(v["rec"].as_str().unwrap_or_default())
                    .map_err(|e| e.to_string())?;
                let records = Record::read_all(&rec).map_err(|e| format!("캡션 레코드: {e:?}"))?;
                let mut c = parse_caption(&records);
                // 캡션 글은 스토리 `x:<표>:cap`이 맞춘다: 있던 문단은 그대로 둔다.
                c.paragraphs = match t.caption.take() {
                    Some(old) => old.paragraphs,
                    None => vec![Paragraph::new_empty()],
                };
                t.caption = Some(c);
            }
        }
        _ => return Err(format!("모르는 표 속성 {name}")),
    }
    Ok(())
}

/// 표 속성 값 안의 서식 열쇠(테두리/배경).
fn prop_keys(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.starts_with("bf.") => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| prop_keys(x, out)),
        Value::Object(m) => m.values().for_each(|x| prop_keys(x, out)),
        _ => {}
    }
}

// ───────────────────────────── 배치 ─────────────────────────────

/// 앵커 칸: (행 색인, 열 색인, 행 수, 열 수).
pub type Anchor = (usize, usize, usize, usize);

/// 상태가 정하는 표 배치.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub tid: u64,
    pub rows: Vec<u64>,
    pub cols: Vec<u64>,
    /// 행 우선 차례.
    pub anchors: Vec<Anchor>,
}

impl Layout {
    pub fn of(st: &HwpDoc, t: u64) -> Layout {
        Self::with(st, t, st.seq_ids(&rows_key(t)), st.seq_ids(&cols_key(t)))
    }

    /// 행·열 목록을 따로 준 배치(span은 상태 값).
    pub fn with(st: &HwpDoc, t: u64, rows: Vec<u64>, cols: Vec<u64>) -> Layout {
        let (nr, nc) = (rows.len(), cols.len());
        let mut covered = vec![false; nr * nc];
        let mut anchors = Vec::new();
        for r in 0..nr {
            for c in 0..nc {
                if covered[r * nc + c] {
                    continue;
                }
                let [rs, cs]: [usize; 2] = st
                    .reg
                    .0
                    .get(&cell_reg(rows[r], cols[c], "span"))
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or([1, 1]);
                let mut w = 1;
                while w < cs.min(nc - c) && !covered[r * nc + c + w] {
                    w += 1;
                }
                let mut h = 1;
                while h < rs.min(nr - r) && (c..c + w).all(|x| !covered[(r + h) * nc + x]) {
                    h += 1;
                }
                for y in r..r + h {
                    for x in c..c + w {
                        covered[y * nc + x] = true;
                    }
                }
                anchors.push((r, c, h, w));
            }
        }
        Layout {
            tid: t,
            rows,
            cols,
            anchors,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() || self.cols.is_empty()
    }

    /// (행 id, 열 id)가 앵커인 배치 칸.
    pub fn anchor_of(&self, rid: u64, cid: u64) -> Option<Anchor> {
        let r = self.rows.iter().position(|&x| x == rid)?;
        let c = self.cols.iter().position(|&x| x == cid)?;
        self.anchors
            .iter()
            .copied()
            .find(|&(ar, ac, ..)| ar == r && ac == c)
    }

    /// 앵커 칸의 실제 속성: 배치가 정한 span, 레지스터, 없으면 같은 열(너비)·행(높이)의 첫 값, 기본값.
    pub fn prop(&self, st: &HwpDoc, a: Anchor, name: &str, keys: &Keys) -> Value {
        let (r, c, rs, cs) = a;
        if name == "span" {
            return json!([rs, cs]);
        }
        let (rid, cid) = (self.rows[r], self.cols[c]);
        if let Some(v) = st.reg.0.get(&cell_reg(rid, cid, name)) {
            // 동시 지우기로 span이 잘린 칸은 크기도 남은 칸 수만큼 줄인다(같은 열 칸 폭과 맞게).
            let span = st.reg.0.get(&cell_reg(rid, cid, "span"));
            let at = |i: usize| span.and_then(|s| s.get(i)).and_then(Value::as_u64);
            let (kept, had) = match name {
                "w" => (cs as u64, at(1)),
                "h" => (rs as u64, at(0)),
                _ => return v.clone(),
            };
            return match (v.as_u64(), had) {
                (Some(n), Some(had)) if had > kept => json!(n * kept / had),
                _ => v.clone(),
            };
        }
        // 크기는 그 열(행)을 넣을 때 실은 값. 합친 칸은 덮은 열(행) 값의 합.
        let size = |list: &str, ids: &[u64], from: usize, n: usize| -> Value {
            let vals = st.seqs.get(list).map(|s| &s.0[..]).unwrap_or_default();
            let one = |id: u64| {
                vals.iter()
                    .find(|e| e.0 == id)
                    .and_then(|e| e.1.get(name))
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_SIZE as u64)
            };
            json!(ids[from..from + n].iter().map(|&id| one(id)).sum::<u64>())
        };
        match name {
            "w" => size(&cols_key(self.tid), &self.cols, c, cs),
            "h" => size(&rows_key(self.tid), &self.rows, r, rs),
            _ => cell_prop(&Cell::default(), name, keys),
        }
    }
}

// ───────────────────────────── 잡기 ─────────────────────────────

/// 두 서명 목록의 최장 공통 부분열 짝: `a[i]`에 맞는 `b` 색인.
fn align<S: PartialEq>(a: &[S], b: &[S]) -> Vec<Option<usize>> {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = vec![None; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out[i] = Some(j);
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// 스토리 `story`(상태, 바뀐 뒤)의 개체와 문서 문단 `paras`의 개체를 차례로 짝지어 표 속을 잡는다.
pub fn capture_tables(
    st: &HwpDoc,
    paras: &[Paragraph],
    story: &Delta,
    keys: &Keys,
    ids: &mut dyn IdGen,
    sets: &mut Vec<(String, Value)>,
    out: &mut Vec<HwpOp>,
) -> Result<(), String> {
    let objs = obj_ids(story);
    let order = obj_order(paras);
    if objs.len() != order.len() {
        return Err("스토리 개체 수가 문서와 다르다".into());
    }
    for (id, (pi, ci)) in objs.into_iter().zip(order) {
        let c = &paras[pi].controls[ci];
        match c {
            Control::Table(t) => capture_table(st, t, id, keys, ids, sets, out)?,
            c => {
                let data = paras[pi].ctrl_data_records.get(ci).cloned().flatten();
                capture_object(st, c, data.as_deref(), id, keys, out);
            }
        }
        // 개체 안 문단 그릇(글상자·캡션·각주 …)의 글은 그릇마다 스토리로.
        for (name, list) in container_lists(c) {
            capture_list(st, &inner_key(id, &name), list, keys, ids, sets, out)?;
        }
    }
    Ok(())
}

/// 문단 목록 하나(칸·개체 그릇)를 스토리 `key`로 잡는다. 상태에 없는 글은 빈 문단 하나로 본다.
/// 달라졌으면 빈 글에서부터 싣는다. 안의 개체는 글 op보다 먼저 낸다.
fn capture_list(
    st: &HwpDoc,
    key: &str,
    paras: &[Paragraph],
    keys: &Keys,
    ids: &mut dyn IdGen,
    sets: &mut Vec<(String, Value)>,
    out: &mut Vec<HwpOp>,
) -> Result<(), String> {
    let (change, story) = match st.text.0.get(key) {
        Some(old) => story_diff(old, paras, keys, ids)?,
        None => match story_diff(&cell_story(st, key, keys), paras, keys, ids)? {
            (None, story) => (None, story),
            _ => story_diff(&Delta::new(), paras, keys, ids)?,
        },
    };
    capture_tables(st, paras, &story, keys, ids, sets, out)?;
    if let Some(change) = change {
        for k in used_keys(&change) {
            ensure_key(&st.reg, keys, &k, sets)?;
        }
        out.push(text_op(key, change));
    }
    Ok(())
}

/// 칸 글 서명(개체 id를 지운 스토리 JSON)과 span.
type Sig = Vec<(String, u16, u16)>;

fn story_sig(d: &Delta) -> String {
    serde_json::to_string(&erase_ids(d)).unwrap_or_default()
}

fn seq_op(key: String, op: SeqOp) -> HwpOp {
    HwpOp::Seq(KeyedSeq { key, op })
}

/// 문서 행(열) 차례 -> 상태 행(열) id. 수가 같으면 그대로, 다르면 서명 LCS(`None`은 새 행).
/// 상태에서 사라질 행은 지우기 op, 새 행은 id를 받아 넣기 op로 `out`에 낸다.
/// 행 높이(`rows`)나 열 폭. span 1 칸이 있으면 그 최댓값, 합친 칸만 있으면 합친 칸 크기에서 아는
/// 줄 크기를 빼고 모르는 줄 수로 나눈 값. 그것도 없으면 0.
fn grid_sizes(t: &Table, rows: bool) -> Vec<u32> {
    let place = |c: &Cell| {
        if rows {
            (c.row as usize, c.row_span.max(1) as usize, c.height)
        } else {
            (c.col as usize, c.col_span.max(1) as usize, c.width)
        }
    };
    let n = if rows { t.row_count } else { t.col_count } as usize;
    let mut known = vec![None::<u32>; n];
    for (at, span, size) in t.cells.iter().map(place) {
        if span == 1 && at < n {
            known[at] = Some(known[at].map_or(size, |k| k.max(size)));
        }
    }
    let mut out: Vec<u32> = known.iter().map(|k| k.unwrap_or(0)).collect();
    for (at, span, size) in t.cells.iter().map(place) {
        let range = at.min(n)..(at + span).min(n);
        let unknown = range.clone().filter(|&i| known[i].is_none()).count() as u32;
        if unknown == 0 {
            continue;
        }
        let rest: u32 = range.clone().filter_map(|i| known[i]).sum();
        let each = size.saturating_sub(rest) / unknown;
        for i in range.filter(|&i| known[i].is_none()) {
            out[i] = out[i].max(each);
        }
    }
    out
}

fn match_ids(
    key: String,
    old: &[u64],
    doc_sigs: &[Sig],
    st_sigs: &[Sig],
    fresh: bool,
    value: &dyn Fn(usize) -> Value,
    ids: &mut dyn IdGen,
    out: &mut Vec<HwpOp>,
) -> Result<Vec<u64>, String> {
    let map: Vec<Option<usize>> = if fresh {
        vec![None; doc_sigs.len()]
    } else if doc_sigs.len() == old.len() {
        (0..old.len()).map(Some).collect()
    } else {
        align(doc_sigs, st_sigs)
    };
    let kept: Vec<bool> = (0..old.len()).map(|j| map.contains(&Some(j))).collect();
    for j in (0..old.len()).rev() {
        if !kept[j] {
            out.push(seq_op(key.clone(), SeqOp::Del { i: j, id: old[j] }));
        }
    }
    let mut now = Vec::with_capacity(map.len());
    for (i, m) in map.iter().enumerate() {
        let id = match m {
            Some(j) => old[*j],
            None => {
                let id = ids.next_id().ok_or("id가 모자란다")?;
                out.push(seq_op(key.clone(), SeqOp::Ins { i, id, v: value(i) }));
                id
            }
        };
        now.push(id);
    }
    Ok(now)
}

fn capture_table(
    st: &HwpDoc,
    t: &Table,
    tid: u64,
    keys: &Keys,
    ids: &mut dyn IdGen,
    sets: &mut Vec<(String, Value)>,
    out: &mut Vec<HwpOp>,
) -> Result<(), String> {
    let lay = Layout::of(st, tid);
    let (nr, nc) = (t.row_count as usize, t.col_count as usize);
    // 행이나 열이 하나도 없는 상태는 문서에서 빈 칸 하나다(`Project::rebuild`): 그 칸이 그대로면
    // 같다고 본다. 글이나 속성을 고쳤으면 새 행·열 하나로 싣는다(크기는 저장본 맞춤이 바꿀 수 있어 뺀다).
    let placeholder = lay.is_empty()
        && nr == 1
        && nc == 1
        && t.cells.first().is_none_or(|c| is_placeholder(c, keys));
    // 행·열 서명: 그 행(열)에 앵커가 있는 칸들의 글과 span.
    let doc_sig = |row: bool, i: usize| -> Sig {
        t.cells
            .iter()
            .filter(|c| (if row { c.row } else { c.col }) as usize == i)
            .map(|c| {
                let d = paras_to_delta(&c.paragraphs, keys, &mut |_, _, _| 0);
                (story_sig(&d), c.row_span, c.col_span)
            })
            .collect()
    };
    let st_sig = |row: bool, i: usize| -> Sig {
        lay.anchors
            .iter()
            .filter(|a| (if row { a.0 } else { a.1 }) == i)
            .map(|a| {
                let d = cell_story(st, &cell_key(lay.rows[a.0], lay.cols[a.1]), keys);
                (story_sig(&d), a.2 as u16, a.3 as u16)
            })
            .collect()
    };
    let rows_differ = nr != lay.rows.len();
    let cols_differ = nc != lay.cols.len();
    // 행·열 수가 둘 다 바뀌면(한 번의 잡기에서는 드물다) 짝을 짓지 않고 새로 싣는다.
    let fresh = rows_differ && cols_differ;
    let sigs = |row: bool, n: usize, f: &dyn Fn(bool, usize) -> Sig| -> Vec<Sig> {
        if (row && rows_differ || !row && cols_differ) && !fresh {
            (0..n).map(|i| f(row, i)).collect()
        } else {
            vec![Vec::new(); n]
        }
    };
    if placeholder {
        return capture_table_props(st, t, tid, keys, sets, out);
    }
    // 새 행·열 값에 그때 높이·폭을 싣는다. 칸 크기 속성이 없는 칸(동시에 넣은 행과 열이 만난 칸)의
    // 기본값이 된다. 목록 값은 바뀌지 않으니 기본값이 다른 칸 편집에 따라 흔들리지 않는다.
    let heights = grid_sizes(t, true);
    let widths = grid_sizes(t, false);
    let rows = match_ids(
        rows_key(tid),
        &lay.rows,
        &sigs(true, nr, &doc_sig),
        &sigs(true, lay.rows.len(), &st_sig),
        fresh,
        &|i| json!({ "h": heights.get(i).copied().filter(|&h| h > 0).unwrap_or(DEFAULT_SIZE) }),
        ids,
        out,
    )?;
    let cols = match_ids(
        cols_key(tid),
        &lay.cols,
        &sigs(false, nc, &doc_sig),
        &sigs(false, lay.cols.len(), &st_sig),
        fresh,
        &|i| json!({ "w": widths.get(i).copied().filter(|&w| w > 0).unwrap_or(DEFAULT_SIZE) }),
        ids,
        out,
    )?;
    let now = Layout::with(st, tid, rows.clone(), cols.clone());
    for cell in &t.cells {
        let (Some(&rid), Some(&cid)) = (rows.get(cell.row as usize), cols.get(cell.col as usize))
        else {
            return Err("칸 자리가 표 밖이다".into());
        };
        capture_list(st, &cell_key(rid, cid), &cell.paragraphs, keys, ids, sets, out)?;
        // 이번 잡기의 행·열 목록으로 본 배치와 비긴다: 행·열을 넣거나 빼면 잘렸던 span이 다시
        // 펴질 수 있다. 새 행·열의 칸은 상태에 없던 칸이니 값을 다 적는다.
        let before = if lay.rows.contains(&rid) && lay.cols.contains(&cid) {
            now.anchor_of(rid, cid)
        } else {
            None
        };
        let cur = |name: &str| match before {
            Some(a) => Some(now.prop(st, a, name, keys)),
            None => st.reg.0.get(&cell_reg(rid, cid, name)).cloned(),
        };
        // 저장된 span이 동시 지우기로 잘린 칸은 크기를 잘린 만큼 줄여 본다(`Layout::prop`). 이 칸의
        // span·크기를 고치면 셋을 함께 문서 값으로 적는다: 크기만 적으면 다음 잡기에서 또 줄여 보게 된다.
        let clipped = st
            .reg
            .0
            .get(&cell_reg(rid, cid, "span"))
            .is_some_and(|s| *s != cell_prop(cell, "span", keys));
        let sized = ["span", "w", "h"];
        let resize = clipped
            && sized
                .iter()
                .any(|n| cur(n).as_ref() != Some(&cell_prop(cell, n, keys)));
        for name in CELL_PROPS {
            let v = cell_prop(cell, name, keys);
            let forced = resize && sized.contains(&name);
            if forced || cur(name).as_ref() != Some(&v) {
                let mut ks = Vec::new();
                prop_keys(&v, &mut ks);
                for k in ks {
                    ensure_key(&st.reg, keys, &k, sets)?;
                }
                out.push(HwpOp::Reg(RegOp::set(cell_reg(rid, cid, name), v)));
            }
        }
    }
    capture_table_props(st, t, tid, keys, sets, out)
}

fn capture_table_props(
    st: &HwpDoc,
    t: &Table,
    tid: u64,
    keys: &Keys,
    sets: &mut Vec<(String, Value)>,
    out: &mut Vec<HwpOp>,
) -> Result<(), String> {
    for name in TABLE_PROPS {
        let v = table_prop(t, name, keys);
        let rk = table_reg(tid, name);
        if st.reg.0.get(&rk) != Some(&v) {
            let mut ks = Vec::new();
            prop_keys(&v, &mut ks);
            for k in ks {
                ensure_key(&st.reg, keys, &k, sets)?;
            }
            out.push(HwpOp::Reg(RegOp::set(rk, v)));
        }
    }
    Ok(())
}

// ───────────────────────────── 투영 ─────────────────────────────

/// 칸 글 스토리. 상태에 없으면(동시 행·열 삽입이 만난 칸) 빈 문단 하나.
pub fn cell_story(st: &HwpDoc, key: &str, keys: &Keys) -> Delta {
    match st.text.0.get(key) {
        Some(d) => d.clone(),
        None => paras_to_delta(&[Paragraph::new_empty()], keys, &mut |_, _, _| 0),
    }
}

/// 행·열이 없는 표 자리 칸(`Project::rebuild`이 만든 그대로)인가.
fn is_placeholder(c: &Cell, keys: &Keys) -> bool {
    let empty = Cell::new_empty(0, 0, DEFAULT_SIZE, DEFAULT_SIZE, 0);
    paras_to_delta(&c.paragraphs, keys, &mut |_, _, _| 0)
        == paras_to_delta(&empty.paragraphs, keys, &mut |_, _, _| 0)
        && CELL_PROPS
            .iter()
            .filter(|n| !matches!(**n, "w" | "h" | "lhw" | "extra"))
            .all(|n| cell_prop(c, n, keys) == cell_prop(&empty, n, keys))
}

/// 상태 열쇠가 딸린 표 id(`rows:`·`cols:`·`t:`·`c:` 열쇠). 칸 열쇠는 그 행이 든 표.
pub fn table_of(st: &HwpDoc, key: &str) -> Option<u64> {
    let num = |s: &str| s.parse::<u64>().ok();
    if let Some(t) = key
        .strip_prefix("rows:")
        .or_else(|| key.strip_prefix("cols:"))
    {
        return num(t);
    }
    if let Some(rest) = key.strip_prefix("t:") {
        return num(rest.split(':').next()?);
    }
    let rest = key.strip_prefix("c:")?;
    let rid = num(rest.split('.').next()?)?;
    st.seqs
        .iter()
        .filter(|(k, _)| k.starts_with("rows:"))
        .find(|(_, s)| s.0.iter().any(|e| e.0 == rid))
        .and_then(|(k, _)| num(&k["rows:".len()..]))
}

/// 표 개체 속성(`t:*:obj`) 두 값이 높이(개체 공통 속성 16~19바이트)만 다른가. 파일에서 읽은 값은 끝의 0인
/// 선택 필드가 없을 수 있어 짧은 쪽 끝을 0으로 채워 본다.
pub fn height_only(old: Option<&Value>, new: Option<&Value>) -> bool {
    let rec = |v: Option<&Value>| v.and_then(|v| v["rec"].as_str()).and_then(|s| B64.decode(s).ok());
    let (Some(a), Some(b)) = (rec(old), rec(new)) else { return false };
    let n = a.len().max(b.len());
    let at = |r: &[u8], i: usize| r.get(i).copied().unwrap_or(0);
    a.len().min(b.len()) >= 20 && (0..n).filter(|i| !(16..20).contains(i)).all(|i| at(&a, i) == at(&b, i))
}

/// 받은 표 하나의 행·열 수 상한(모델의 `u16` 칸 번호를 넘지 않게)과 칸 수 상한(배치 격자 메모리).
pub const MAX_LINES: usize = u16::MAX as usize;
pub const MAX_CELLS: usize = 1 << 20;

/// 행·열 목록을 바꾼 op 뒤 그 표가 상한 안인지. 다른 열쇠는 보지 않는다.
pub fn check_size(st: &HwpDoc, key: &str) -> Result<(), String> {
    let Some(t) = key.strip_prefix("rows:").or_else(|| key.strip_prefix("cols:")) else {
        return Ok(());
    };
    let len = |k: String| st.seqs.get(&k).map_or(0, |s| s.0.len());
    let (nr, nc) = (len(format!("rows:{t}")), len(format!("cols:{t}")));
    if nr > MAX_LINES || nc > MAX_LINES || nr.saturating_mul(nc) > MAX_CELLS {
        return Err(format!("받은 표가 너무 크다({nr}행 {nc}열)"));
    }
    Ok(())
}

/// 받은 변경 하나(묶음)가 표들을 한 번에 키울 수 있는 칸 수 상한. 이미 있는 표의 크기는 보지 않는다
/// ([`MAX_CELLS`]까지 큰 표도 연다). 행·열 op 하나는 원소 하나라서 op마다 세면 행·열을 한 줄씩 보내 막지 못하니,
/// 받는 단위(변경 하나)마다 늘어난 칸을 더한다. 보내는 쪽은 이 상한 아래 묶음으로 나눠 보낸다. 저장본 숨은 자료·
/// show에는 걸지 않는다: 저장본은 이 상한보다 큰 표를 지운 상태도 싣고, 표 하나의 상한([`check_size`])만 본다
/// (show는 보이는 표에 더하는 칸 수 합을 따로 본다, `hidden::MAX_SHOW_CELLS`).
pub const MAX_GROW_CELLS: usize = 1 << 16;

#[cfg(test)]
thread_local! {
    /// 시험이 작은 표로 상한을 넘겨 보도록 낮추는 값.
    pub static GROW_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_GROW_CELLS) };
}

pub(crate) fn max_grow() -> usize {
    #[cfg(test)]
    return GROW_CAP.with(|c| c.get());
    #[cfg(not(test))]
    MAX_GROW_CELLS
}

/// 보낼 묶음이 표 `t`에 행 `r`개·열 `c`개를 넣을 때 받는 쪽이 셀 칸 수의 어림. `st`는 이미 그 넣기를 반영한
/// 내 상태라 지금 크기에서 넣은 만큼 뺀 크기를 받기 전 크기로 본다.
pub fn sent_growth(st: &HwpDoc, t: &str, r: usize, c: usize) -> usize {
    let len = |k: String| st.seqs.get(&k).map_or(0, |s| s.0.len());
    let (nr, nc) = (len(format!("rows:{t}")).max(r), len(format!("cols:{t}")).max(c));
    nr * nc - (nr - r) * (nc - c)
}

/// 받은 `ops`를 `st`에 얹으면 표들에 더해지는 칸 수가 [`MAX_GROW_CELLS`] 안인지, 얹기 전에 본다. 행·열 넣기만
/// 세고 지우기는 빼지 않는다(위 끝). 받은 변경에만 건다: 저장본 숨은 자료·show와 내 편집을 되돌리는 것(되돌리기,
/// 저장본 만들기, 다시 열기)은 이미 방에 있던 칸을 돌려놓는 것이라 걸지 않는다.
pub fn check_growth(st: &HwpDoc, ops: &[HwpOp]) -> Result<(), String> {
    let mut add: HashMap<&str, (usize, usize)> = HashMap::new();
    for op in ops {
        let HwpOp::Seq(KeyedSeq { key, op: SeqOp::Ins { .. } }) = op else { continue };
        if let Some(t) = key.strip_prefix("rows:") {
            add.entry(t).or_default().0 += 1;
        } else if let Some(t) = key.strip_prefix("cols:") {
            add.entry(t).or_default().1 += 1;
        }
    }
    let len = |k: String| st.seqs.get(&k).map_or(0, |s| s.0.len());
    let mut grown = 0usize;
    for (t, (r, c)) in &add {
        let (nr, nc) = (len(format!("rows:{t}")), len(format!("cols:{t}")));
        let (mr, mc) = (nr + r, nc + c);
        // 표 하나의 상한을 넘으면 그 말로 거절한다(얹은 뒤 `check_size`와 같은 말).
        if mr > MAX_LINES || mc > MAX_LINES || mr.saturating_mul(mc) > MAX_CELLS {
            return Err(format!("받은 표가 너무 크다({mr}행 {mc}열)"));
        }
        grown += mr * mc - nr * nc;
    }
    if grown > max_grow() {
        return Err(format!("받은 변경이 표를 한 번에 너무 키운다(칸 {grown}개)"));
    }
    Ok(())
}

/// 개체가 개체를 담는 깊이 상한. 실제 문서는 표 속 표·글상자 속 표가 몇 겹이면 끝난다. 받은 상태가
/// 개체를 제 안에 담거나(고리) 끝없이 담으면 이 깊이에서 받지 않는다.
pub const MAX_NEST: usize = 32;

/// 상태 전체에서 본문부터 개체가 몇 겹 담겼는지 재어 [`MAX_NEST`]를 넘으면 거절한다. `make_obj`의 깊이는 받은
/// 묶음 하나 안에서만 세므로, 묶음을 나눠 이미 있는 그릇 안에 이어 담으면 그것만으로는 막지 못한다.
pub fn check_nest(st: &HwpDoc) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    let mut todo: Vec<(String, usize)> =
        st.seq_ids(super::engine::SECS).into_iter().map(|sid| (super::engine::body_key(sid), 0)).collect();
    while let Some((key, depth)) = todo.pop() {
        for (id, kind) in obj_kinds(&st.story(&key)) {
            if !seen.insert(id) {
                continue;
            }
            let d = depth + 1;
            if d > MAX_NEST {
                return Err(format!("개체가 {MAX_NEST}겹보다 깊게 담겼다"));
            }
            let pre = super::object::inner_key(id, "");
            todo.extend(
                st.text.0.range(pre.clone()..).map(|(k, _)| k).take_while(|k| k.starts_with(&pre)).map(|k| (k.clone(), d)),
            );
            if kind == "tbl" {
                let lay = Layout::of(st, id);
                for &(y, x, _, _) in &lay.anchors {
                    todo.push((cell_key(lay.rows[y], lay.cols[x]), d));
                }
            }
        }
    }
    Ok(())
}

/// 표(속 표 포함)를 문서에 풀 때 필요한 서식 열쇠.
pub fn table_keys(st: &HwpDoc, tid: u64, keys: &Keys, out: &mut BTreeSet<String>) {
    table_keys_in(st, tid, keys, out, &mut BTreeSet::new());
}

/// 이미 들른 개체(`seen`)는 다시 들르지 않는다(고리·같은 개체 거듭 담기). 짓기는 [`Project`]가 막는다.
fn table_keys_in(
    st: &HwpDoc,
    tid: u64,
    keys: &Keys,
    out: &mut BTreeSet<String>,
    seen: &mut BTreeSet<u64>,
) {
    let lay = Layout::of(st, tid);
    let mut ks = Vec::new();
    for &a in &lay.anchors {
        let story = cell_story(st, &cell_key(lay.rows[a.0], lay.cols[a.1]), keys);
        out.extend(used_keys(&story));
        story_bins(st, &story, out);
        for (id, kind) in obj_kinds(&story) {
            obj_keys_in(st, id, &kind, keys, out, seen);
        }
        for name in CELL_PROPS {
            prop_keys(&lay.prop(st, a, name, keys), &mut ks);
        }
    }
    for name in TABLE_PROPS {
        if let Some(v) = st.reg.0.get(&table_reg(tid, name)) {
            prop_keys(v, &mut ks);
        }
    }
    out.extend(ks);
}

/// 개체 하나(표면 표 속까지, 그릇 글과 그 안 개체까지)를 문서에 풀 때 필요한 서식·그림 자료 열쇠.
pub fn obj_keys(st: &HwpDoc, id: u64, kind: &str, keys: &Keys, out: &mut BTreeSet<String>) {
    obj_keys_in(st, id, kind, keys, out, &mut BTreeSet::new());
}

fn obj_keys_in(
    st: &HwpDoc,
    id: u64,
    kind: &str,
    keys: &Keys,
    out: &mut BTreeSet<String>,
    seen: &mut BTreeSet<u64>,
) {
    if !seen.insert(id) {
        return;
    }
    if kind == "tbl" {
        table_keys_in(st, id, keys, out, seen);
    }
    let pre = format!("x:{id}:");
    for (_, d) in st.text.0.range(pre.clone()..).take_while(|(k, _)| k.starts_with(&pre)) {
        out.extend(used_keys(d));
        story_bins(st, d, out);
        for (cid, ck) in obj_kinds(d) {
            obj_keys_in(st, cid, &ck, keys, out, seen);
        }
    }
}

/// 테두리/배경 참조 값 -> 이 문서 번호(1부터, 0 = 없음).
fn bf_id(v: &Value, keys: &Keys) -> Result<u16, String> {
    match v {
        Value::Null => Ok(0),
        Value::String(s) => keys
            .find(Tbl::Border, s)
            .map(|i| i as u16 + 1)
            .ok_or_else(|| format!("서식 열쇠 {s}가 없다")),
        v => get(v),
    }
}

/// 표를 문서에 풀 때 쓰는 것들. `old_*`은 이번 받기 전 값(문서가 아직 그 모습이다).
pub struct Project<'a> {
    pub st: &'a HwpDoc,
    pub keys: &'a Keys<'a>,
    pub old_lay: &'a HashMap<u64, Layout>,
    pub old_story: &'a HashMap<String, Option<Delta>>,
    /// 새로 만든 표(칸 문단을 다시 흘려야 한다).
    pub fresh: Vec<u64>,
    /// 새로 만든 표 밖 개체(그릇 문단을 다시 흘려야 한다).
    pub made: Vec<u64>,
    /// 받으며 새로 생긴 빈 그릇의 스토리 열쇠(새 캡션 등): 상태 글로 채운다.
    pub added: BTreeSet<String>,
    /// 지금 짓고 있는 개체들(바깥부터). 제 안에 저를 담거나 [`MAX_NEST`]보다 깊으면 짓지 않는다.
    pub building: Vec<u64>,
}

impl Project<'_> {
    /// 상태로 새 표를 만든다(원격이 넣은 표 embed).
    fn new_table(&mut self, tid: u64) -> Result<Table, String> {
        let mut t = Table::default();
        self.rebuild(&mut t, tid)?;
        self.fresh.push(tid);
        Ok(t)
    }

    /// 상태로 새 개체를 만든다(원격이 넣은 embed): 값·표 속에 더해 그릇 글도 상태로 채운다.
    pub fn make_obj(&mut self, id: u64, kind: &str) -> Result<(Control, Option<Vec<u8>>), String> {
        if self.building.contains(&id) {
            return Err(format!("개체 {id}가 제 안에 저를 담는다"));
        }
        if self.building.len() >= MAX_NEST {
            return Err(format!("개체가 {MAX_NEST}겹보다 깊게 담겼다"));
        }
        self.building.push(id);
        let r = self.make_obj_in(id, kind);
        self.building.pop();
        r
    }

    fn make_obj_in(&mut self, id: u64, kind: &str) -> Result<(Control, Option<Vec<u8>>), String> {
        let (mut c, data) = if kind == "tbl" {
            (Control::Table(Box::new(self.new_table(id)?)), None)
        } else {
            let made = make(self.st, id, self.keys)?;
            self.made.push(id);
            made
        };
        for (name, paras) in containers(&mut c) {
            let key = inner_key(id, &name);
            self.added.remove(&key);
            let before = paras_to_delta(paras, self.keys, &mut |_, _, _| 0);
            let after = cell_story(self.st, &key, self.keys);
            self.cell_paras(paras, &before, &after)?;
        }
        Ok((c, data))
    }

    /// 칸·그릇 문단 `paras`(지금 `before` 모습)를 `after`에 맞춘다. 새 개체는 상태로 만든다.
    pub fn cell_paras(
        &mut self,
        paras: &mut Vec<Paragraph>,
        before: &Delta,
        after: &Delta,
    ) -> Result<(), String> {
        if before == after {
            return Ok(());
        }
        let kinds: HashMap<u64, String> = obj_kinds(after).into_iter().collect();
        let keys = self.keys;
        let mut err = None;
        let r = reconcile(paras, before, after, keys, &mut |id| {
            let kind = kinds.get(&id).map_or("", String::as_str);
            self.make_obj(id, kind).map_err(|e| err = Some(e)).ok()
        });
        match (r, err) {
            (_, Some(e)) => Err(e),
            (r, None) => r.map(|_| ()).map_err(|e| e.to_string()),
        }
    }

    /// 문서 표 `t`(받기 전 배치 모습)를 상태 표 `tid`에 맞춘다. 남는 칸은 문단을 그대로 두고 고친다.
    pub fn rebuild(&mut self, t: &mut Table, tid: u64) -> Result<(), String> {
        let st = self.st;
        let keys = self.keys;
        // 어느 길(받은 op·숨은 자료·되돌리기)로 온 상태든 상한을 넘는 표는 짓지 않는다(칸 번호 `u16`, 배치 격자 메모리).
        check_size(st, &format!("rows:{tid}"))?;
        let lay = Layout::of(st, tid);
        let old = self
            .old_lay
            .get(&tid)
            .cloned()
            .unwrap_or_else(|| lay.clone());
        // 받기 전 칸을 (행 id, 열 id)로. 빈 표 자리 칸(행·열이 0개일 때)은 버린다.
        let mut by_id: HashMap<(u64, u64), Cell> = HashMap::new();
        for c in std::mem::take(&mut t.cells) {
            if let (Some(&r), Some(&k)) =
                (old.rows.get(c.row as usize), old.cols.get(c.col as usize))
            {
                by_id.insert((r, k), c);
            }
        }
        let mut cells = Vec::with_capacity(lay.anchors.len().max(1));
        for &a in &lay.anchors {
            let (rid, cid) = (lay.rows[a.0], lay.cols[a.1]);
            let key = cell_key(rid, cid);
            let after = cell_story(st, &key, keys);
            let (mut cell, before) = match by_id.remove(&(rid, cid)) {
                Some(c) => {
                    let before = match self.old_story.get(&key) {
                        Some(Some(d)) => d.clone(),
                        Some(None) => {
                            paras_to_delta(&[Paragraph::new_empty()], keys, &mut |_, _, _| 0)
                        }
                        None => after.clone(),
                    };
                    (c, before)
                }
                None => {
                    let c = Cell::new_empty(0, 0, 0, 0, 0);
                    let before = paras_to_delta(&c.paragraphs, keys, &mut |_, _, _| 0);
                    (c, before)
                }
            };
            self.cell_paras(&mut cell.paragraphs, &before, &after)?;
            for name in CELL_PROPS {
                let v = lay.prop(st, a, name, keys);
                let bf = if name == "bf" { bf_id(&v, keys)? } else { 0 };
                set_cell_prop(&mut cell, name, &v, bf)?;
            }
            cell.row = a.0 as u16;
            cell.col = a.1 as u16;
            cells.push(cell);
        }
        if lay.is_empty() {
            // 동시 지우기로 행이나 열이 하나도 없으면 빈 칸 하나로 둔다(잡기는 이 칸을 상태와 같다고 본다).
            cells.push(Cell::new_empty(0, 0, DEFAULT_SIZE, DEFAULT_SIZE, 0));
            t.row_count = 1;
            t.col_count = 1;
        } else {
            t.row_count = lay.rows.len() as u16;
            t.col_count = lay.cols.len() as u16;
        }
        t.cells = cells;
        let had_cap = t.caption.is_some();
        for name in TABLE_PROPS {
            if let Some(v) = st.reg.0.get(&table_reg(tid, name)) {
                set_table_prop(t, name, v, &mut |v| bf_id(v, keys))?;
            }
        }
        if !had_cap && t.caption.is_some() {
            // 새 캡션은 빈 문단으로 생겼다: 그릇 글을 상태로 채운다.
            self.added.insert(inner_key(tid, "cap"));
        }
        // `Table::insert_row` 끝과 같은 정리.
        t.rebuild_row_sizes();
        t.cells.sort_by_key(|c| (c.row, c.col));
        t.rebuild_grid();
        // 개체 크기는 상태 값(`obj`)이 기준이다. 다만 동시 구조 편집이 만나 행·열 배치가 달라졌거나
        // 칸 폭 합이 개체 폭과 어긋나면 표 명령들처럼 칸에서 다시 잰다(다시 열 때 마지막 열이 늘어나지
        // 않게). 이렇게 바뀐 개체 속성은 받은 쪽이 곧바로 잡아 보내고, 모든 쪽이 같은 값으로 모인다.
        if lay != old {
            t.update_ctrl_dimensions();
        } else if t.base_grid_column_widths().iter().sum::<u32>() != t.common.width {
            let h = t.common.height;
            t.update_ctrl_dimensions();
            t.sync_ctrl_height(h);
        }
        t.layout_page_break_cache = Default::default();
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
