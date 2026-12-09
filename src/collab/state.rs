//! 동시 편집 상태 모델: 스토리 글(`TextDoc`) + 레지스터(`RegDoc`) + 목록(`SeqDoc`). word의 `WordDoc`과 같은 꼴.
//!
//! 키 규약(설계 `sim-impl-hwp.md` 1절)
//! - 글: 구역 본문 `s:<구역 id>`, 표 칸 `c:<행 id>.<열 id>`, 개체 글 `tb:<id>`·`hf:<id>`·`fn:<id>` …
//! - 레지스터: 서식 내용 `k:<열쇠>`, 개체 속성 `o:<id>:<묶음>`, 구역 `sec:<id>:<묶음>` …
//! - 목록: 구역 `secs`, 표 `rows:<표 id>`·`cols:<표 id>`.

use craft_collab_ot::core::{Doc, Invert, OtError, Transform};
use craft_collab_ot::reg::{RegDoc, RegOp};
use craft_collab_ot::seq::{SeqDoc, SeqOp};
use craft_collab_ot::text::{Delta, TextDoc, TextOp};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// 목록 op와 어느 목록인지(key).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename = "seq")]
pub struct KeyedSeq {
    pub key: String,
    pub op: SeqOp,
}

/// wire는 op마다 `"t"`(`text`·`reg`·`seq`)로 갈린다.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum HwpOp {
    Text(TextOp),
    Reg(RegOp),
    Seq(KeyedSeq),
}

impl<'de> Deserialize<'de> for HwpOp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let v = Value::deserialize(d)?;
        fn from<T: serde::de::DeserializeOwned, E: serde::de::Error>(v: Value) -> Result<T, E> {
            serde_json::from_value(v).map_err(E::custom)
        }
        match v.get("t").and_then(Value::as_str) {
            Some("text") => Ok(HwpOp::Text(from(v)?)),
            Some("reg") => Ok(HwpOp::Reg(from(v)?)),
            Some("seq") => Ok(HwpOp::Seq(from(v)?)),
            _ => Err(D::Error::custom("모르는 op 종류")),
        }
    }
}

impl Transform for HwpOp {
    fn transform(&self, other: &Self, a_first: bool) -> Vec<Self> {
        match (self, other) {
            (HwpOp::Text(a), HwpOp::Text(b)) => a
                .transform(b, a_first)
                .into_iter()
                .map(HwpOp::Text)
                .collect(),
            (HwpOp::Reg(a), HwpOp::Reg(b)) => a
                .transform(b, a_first)
                .into_iter()
                .map(HwpOp::Reg)
                .collect(),
            // 같은 원소를 둘이 함께 다시 넣었다(같은 행을 함께 지운 둘이 다 되돌림 등): id가 두 번 들어가지 않게
            // 서버 순서가 앞선 쪽 자리·값을 남긴다. 늦은 쪽은 할 일이 없고, 앞선 쪽은 이미 들어간 원소를 제 자리·값으로 바꾼다.
            (
                HwpOp::Seq(KeyedSeq { key, op: SeqOp::Ins { i, id, v } }),
                HwpOp::Seq(KeyedSeq { key: k2, op: SeqOp::Ins { i: j, id: id2, .. } }),
            ) if key == k2 && id == id2 => {
                if !a_first {
                    return vec![];
                }
                let seq = |op| HwpOp::Seq(KeyedSeq { key: key.clone(), op });
                vec![seq(SeqOp::Del { i: *j, id: *id }), seq(SeqOp::Ins { i: *i, id: *id, v: v.clone() })]
            }
            (HwpOp::Seq(a), HwpOp::Seq(b)) if a.key == b.key => {
                a.op.transform(&b.op, a_first)
                    .into_iter()
                    .map(|op| {
                        HwpOp::Seq(KeyedSeq {
                            key: a.key.clone(),
                            op,
                        })
                    })
                    .collect()
            }
            _ => vec![self.clone()],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HwpDoc {
    pub text: TextDoc,
    pub reg: RegDoc,
    pub seqs: BTreeMap<String, SeqDoc>,
}

impl Doc for HwpDoc {
    type Op = HwpOp;
    fn apply(&mut self, op: &HwpOp) -> Result<(), OtError> {
        match op {
            HwpOp::Text(t) => self.text.apply(t),
            HwpOp::Reg(r) => self.reg.apply(r),
            HwpOp::Seq(s) => self.seqs.entry(s.key.clone()).or_default().apply(&s.op),
        }
    }
    fn canon(&self) -> Value {
        let seqs: Map<String, Value> = self
            .seqs
            .iter()
            .filter(|(_, s)| !s.0.is_empty())
            .map(|(k, s)| (k.clone(), s.canon()))
            .collect();
        serde_json::json!({ "text": self.text.canon(), "reg": self.reg.canon(), "seq": seqs })
    }
}

impl HwpDoc {
    pub fn story(&self, key: &str) -> Delta {
        self.text.0.get(key).cloned().unwrap_or_default()
    }

    pub fn seq_ids(&self, key: &str) -> Vec<u64> {
        self.seqs
            .get(key)
            .map(|s| s.0.iter().map(|e| e.0).collect())
            .unwrap_or_default()
    }
}

impl Invert<HwpDoc> for HwpOp {
    /// 적용 직전의 상태를 받아 효과를 지우는 op 열(적용 순서의 역순으로 적용한다).
    fn invert(&self, before: &HwpDoc) -> Vec<HwpOp> {
        match self {
            HwpOp::Text(t) => t
                .invert(&before.text)
                .into_iter()
                .map(HwpOp::Text)
                .collect(),
            HwpOp::Reg(r) => r.invert(&before.reg).into_iter().map(HwpOp::Reg).collect(),
            HwpOp::Seq(k) => {
                let base = before.seqs.get(&k.key).cloned().unwrap_or_default();
                k.op.invert(&base)
                    .into_iter()
                    .map(|op| {
                        HwpOp::Seq(KeyedSeq {
                            key: k.key.clone(),
                            op,
                        })
                    })
                    .collect()
            }
        }
    }
}

/// 새 개체·구역·행·열 id를 내준다(서버가 연결마다 주는 id 구간에서 꺼낸다).
pub trait IdGen {
    /// 구간이 바닥났으면 `None`(그 편집은 새 임대가 올 때까지 기다려야 한다).
    fn next_id(&mut self) -> Option<u64>;
}

/// 단순 증가 id(처음 열 때의 결정적 id와 시험용).
pub struct Counter(pub u64);

impl IdGen for Counter {
    fn next_id(&mut self) -> Option<u64> {
        self.0 += 1;
        Some(self.0)
    }
}

/// 상태에 바로 적용하는 도우미(시험·처음 상태).
pub fn apply_all(st: &mut HwpDoc, ops: &[HwpOp]) -> Result<(), OtError> {
    ops.iter().try_for_each(|op| st.apply(op))
}

pub fn reg_set(key: impl Into<String>, v: Value) -> HwpOp {
    HwpOp::Reg(RegOp::set(key, v))
}

pub fn text_op(key: &str, delta: Delta) -> HwpOp {
    HwpOp::Text(TextOp {
        key: key.to_string(),
        delta,
    })
}
