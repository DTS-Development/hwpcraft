//! 같은 곳 동시 편집(open 옵션 `sync`)의 JS 쪽 입구. 세션은 문서와 따로 산다: 다시 열기(reset)로
//! `HwpDocument`가 바뀌어도 같은 `HwpSync`에 새 문서를 넘긴다. 문서를 받는 메서드는 그 문서를 고칠 수 있고,
//! 고쳤으면 다시 조판한 뒤 돌려준다(돌려준 `changed`가 참이면 편집기는 다시 그린다).
//!
//! 메서드는 모두 같은 꼴의 JSON(`Tick`)을 돌려준다: `out`(부모 창으로 보낼 메시지), `notices`(사용자 안내),
//! `changed`, `canUndo`·`canRedo`, `waiting`(id를 기다리는 편집이 있다), `resyncing`, `wakeIn`(ms 뒤 `pump`를
//! 다시 부를 것, 없으면 null).

use serde_json::{json, Value};
use wasm_bindgen::prelude::*;

use super::HwpDocument;
use crate::collab::cursor::{place_of, pos_of, Place, Pos};
use crate::collab::session::{Edited, Session};
use crate::parser::FileFormat;

#[wasm_bindgen]
pub struct HwpSync {
    s: Session,
}

/// 저장본: 서버가 확정한 문서의 바이트(연 형식 그대로)와 meta·rev.
#[wasm_bindgen]
pub struct SyncSnapshot {
    bytes: Option<Vec<u8>>,
    meta: String,
    rev: f64,
}

#[wasm_bindgen]
impl SyncSnapshot {
    /// 바이트를 한 번만 꺼낸다.
    #[wasm_bindgen(js_name = takeBytes)]
    pub fn take_bytes(&mut self) -> Result<Vec<u8>, JsValue> {
        self.bytes
            .take()
            .ok_or_else(|| JsValue::from_str("이 저장본의 바이트를 이미 가져갔습니다"))
    }
    /// 저장본 meta(JSON). 다시 열 때 그대로 돌려준다.
    pub fn meta(&self) -> String {
        self.meta.clone()
    }
    pub fn rev(&self) -> f64 {
        self.rev
    }
}

fn rev_of(n: f64) -> Result<u64, JsValue> {
    if n.is_finite() && n >= 0.0 && n.fract() == 0.0 {
        Ok(n as u64)
    } else {
        Err(JsValue::from_str("rev는 0 이상 정수여야 합니다"))
    }
}

fn meta_of(meta: &str) -> Result<Value, JsValue> {
    if meta.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(meta).map_err(|e| JsValue::from_str(&format!("meta: {e}")))
}

#[wasm_bindgen]
impl HwpSync {
    /// 저장본 `rev`로 연 문서에서 시작한다. `meta`는 저장본 meta(JSON, 없으면 빈 문자열).
    #[wasm_bindgen(constructor)]
    pub fn new(
        doc: &mut HwpDocument,
        rev: f64,
        floor: Option<f64>,
        meta: &str,
        read_only: bool,
    ) -> Result<HwpSync, JsValue> {
        let floor = floor.map(rev_of).transpose()?;
        let mut s = Session::start(&mut doc.core, rev_of(rev)?, floor, &meta_of(meta)?, read_only)
            .map_err(|e| JsValue::from_str(&e))?;
        warn_all(s.take_warns());
        Ok(HwpSync { s })
    }

    /// 부모 창 메시지 하나(`hwpcraft:collab-apply`·`collab-ids`·`collab-reject`, JSON).
    pub fn message(&mut self, doc: &mut HwpDocument, msg: &str, now: f64) -> String {
        if let Ok(m) = serde_json::from_str::<Value>(msg) {
            self.s.message(&mut doc.core, &m, now);
        }
        self.tick(doc, now, Value::Null)
    }

    /// 명령 하나가 끝났다. `merge`면 바로 앞 되돌리기 단계에 합친다. `result`: nothing·sent·waiting·reverted.
    pub fn edited(&mut self, doc: &mut HwpDocument, merge: bool, now: f64) -> String {
        let r = match self.s.edited(&mut doc.core, merge, now) {
            Edited::Nothing => "nothing",
            Edited::Sent => "sent",
            Edited::Waiting => "waiting",
            Edited::Reverted => "reverted",
        };
        self.tick(doc, now, json!({ "result": r }))
    }

    /// 내 편집 되돌리기(`redo`면 다시 하기). `done`: 한 것이 있으면 참.
    pub fn undo(&mut self, doc: &mut HwpDocument, redo: bool, now: f64) -> String {
        let done = self.s.undo(&mut doc.core, redo);
        self.tick(doc, now, json!({ "done": done }))
    }

    /// 보낼 것을 꺼낸다(시간이 지나 다시 보낼 것 포함).
    pub fn pump(&mut self, doc: &mut HwpDocument, now: f64) -> String {
        self.tick(doc, now, Value::Null)
    }

    /// 다시 시작하지 않는 sync-state(재접속).
    pub fn welcome(&mut self, floor: Option<f64>) -> Result<(), JsValue> {
        let floor = floor.map(rev_of).transpose()?;
        self.s.welcome(floor);
        Ok(())
    }

    /// 새 저장본으로 다시 연 문서(reset). 미확정 편집을 그 위에 다시 얹는다. `lost`: 얹지 못한 편집 수.
    pub fn reset(
        &mut self,
        doc: &mut HwpDocument,
        rev: f64,
        floor: Option<f64>,
        meta: &str,
        now: f64,
    ) -> Result<String, JsValue> {
        let floor = floor.map(rev_of).transpose()?;
        let lost = self
            .s
            .reset(&mut doc.core, rev_of(rev)?, floor, &meta_of(meta)?)
            .map_err(|e| JsValue::from_str(&e))?;
        // 다시 연 문서 위에 미확정 편집을 얹었다: 한 번은 문서 전체를 다시 짠다(전처럼).
        doc.core.rebuild_derived_state();
        Ok(self.tick(doc, now, json!({ "lost": lost })))
    }

    /// 서버 저장본(확정된 문서, 미확정 편집 제외). 연 형식이 HWPX면 HWPX, 아니면 HWP.
    pub fn snapshot(&self, doc: &HwpDocument) -> Result<SyncSnapshot, JsValue> {
        let hwpx = doc.core.source_format == FileFormat::Hwpx;
        let (bytes, meta, rev, warns) = self
            .s
            .snapshot(&doc.core, hwpx)
            .map_err(|e| JsValue::from_str(&e))?;
        warn_all(warns);
        Ok(SyncSnapshot {
            bytes: Some(bytes),
            meta: meta.to_string(),
            rev: rev as f64,
        })
    }

    /// 편집기 위치(`DocumentPosition` JSON) → 동시 편집 위치(`{k, p}` JSON). 실을 수 없으면 빈 문자열.
    #[wasm_bindgen(js_name = posOf)]
    pub fn pos_of(&self, doc: &HwpDocument, place: &str) -> String {
        serde_json::from_str::<Place>(place)
            .ok()
            .and_then(|at| pos_of(&self.s.st, &doc.core, &at))
            .and_then(|p| serde_json::to_string(&p).ok())
            .unwrap_or_default()
    }

    /// 동시 편집 위치 → 편집기 위치. 그 자리가 없어졌으면 빈 문자열.
    #[wasm_bindgen(js_name = placeOf)]
    pub fn place_of(&self, doc: &HwpDocument, pos: &str) -> String {
        serde_json::from_str::<Pos>(pos)
            .ok()
            .and_then(|p| place_of(&self.s.st, &doc.core, &p))
            .and_then(|at| serde_json::to_string(&at).ok())
            .unwrap_or_default()
    }

    /// 받은 변경·되돌리기를 따라 옮길 위치들(`[{k, p}]` JSON). 읽을 수 없으면 비운다.
    #[wasm_bindgen(js_name = setTracked)]
    pub fn set_tracked(&mut self, list: &str) {
        self.s.tracked = serde_json::from_str(list).unwrap_or_default();
    }

    /// 옮겨진 위치들(`setTracked` 차례 그대로).
    pub fn tracked(&self) -> String {
        serde_json::to_string(&self.s.tracked).unwrap_or_else(|_| "[]".into())
    }

    fn tick(&mut self, doc: &mut HwpDocument, now: f64, extra: Value) -> String {
        warn_all(self.s.take_warns());
        self.s.pump(now);
        // 받은 변경·되돌리기는 apply_remote가 바뀐 문단·구역만 다시 흘리고 쪽을 나눈다(서식표가 바뀌면 스타일도
        // 다시 푼다). 문서 전체를 다시 짜지 않는다.
        let changed = self.s.take_touched();
        let mut t = json!({
            "out": self.s.take_outbox(),
            "notices": self.s.take_notices(),
            "changed": changed,
            "canUndo": self.s.can_undo(),
            "canRedo": self.s.can_redo(),
            "waiting": self.s.waiting(),
            "resyncing": self.s.resyncing(),
            "wakeIn": self.s.wake_in(now),
        });
        if let (Value::Object(t), Value::Object(x)) = (&mut t, extra) {
            t.extend(x);
        }
        t.to_string()
    }
}

/// 개발자 경고를 브라우저 콘솔에 남긴다(사용자 안내가 아니다).
fn warn_all(warns: Vec<String>) {
    for w in warns {
        #[cfg(target_arch = "wasm32")]
        web_sys::console::warn_1(&JsValue::from_str(&format!("[hwpcraft collab] {w}")));
        #[cfg(not(target_arch = "wasm32"))]
        let _ = w;
    }
}
