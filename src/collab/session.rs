//! 호스트 중계(open 옵션 `sync`): 부모 창과 주고받는 `hwpcraft:collab-*` 메시지를 차례대로 받아 상태·문서를 맞춘다.
//!
//! 호스트에서: `collab-sync-state {rev, reset, floor, meta}`(시작·다시 열기는 [`Session::start`]·[`Session::reset`],
//! 그 밖은 [`Session::welcome`]), `collab-apply {changes, floor}`, `collab-ids {from, count | error, code}`,
//! `collab-reject {seq, reason}`([`Session::message`]). 호스트로: `collab-changed`·`collab-id-lease`·`collab-resync`
//! ([`Session::take_outbox`]). word(`host_sync.rs`)와 같은 규칙: rev 건너뜀·받을 수 없는 변경은 resync, `stale`은 지금
//! rev에서 다시 내고 같은 rev에서 거듭되면 resync, `invalid`·`limit`은 묶음을 반씩 줄여 잠시 뒤 다시.
//!
//! 편집기는 명령이 끝날 때마다 [`Session::edited`]로 문서가 달라진 만큼을 잡는다. id가 모자라면 그 편집은 문서에
//! 남겨 둔 채 받은 변경을 붙들고 임대를 청하며, 임대가 오면 다시 잡는다(잡기는 차분이라 한 번만 나간다).

use std::collections::{BTreeMap, HashMap, VecDeque};

use craft_collab_ot::client::{Entry, SyncClient};
use craft_collab_ot::core::{transform_seq, Doc, Invert};
use craft_collab_ot::reg::RegOp;
use craft_collab_ot::seq::SeqOp;
use craft_collab_ot::text::{Delta, Insert, Op as DOp};
use serde_json::{json, Value};

use super::cursor::{shift, Pos};
use super::engine::{
    apply_local, apply_remote, apply_remote_keyed, body_key, capture, capture_step, capture_step_from, kept_key, open_state, InfoSeen, SECS,
};
use super::formats::{KeyMemo, Keys};
use super::hidden;
use super::history::History;
use super::object::{inner_key, inner_owner};
use super::state::{text_op, Counter, HwpDoc, HwpOp, IdGen, KeyedSeq};
use super::story::{obj_ids, obj_kinds};
use super::table::{cell_key, check_growth, cols_key, max_grow, rows_key, sent_growth, Layout};
use crate::document_core::DocumentCore;

/// 메시지 접두어.
const PREFIX: &str = "hwpcraft";
/// 한 번에 청하는 id 수. 받은 가장 큰 임대의 1/4 아래로 남으면 미리 청한다.
pub const LEASE: u64 = 4096;
/// 한 묶음의 op 수 상한(서버는 2,000까지 받는다).
const MAX_BUNDLE_OPS: usize = 1_000;
/// 한 묶음의 op JSON 크기 상한(서버는 1 MiB 넘는 변경을 거절한다). op 하나가 이보다 크면 그 편집은 되돌린다.
pub const MAX_BUNDLE_BYTES: usize = 960 * 1024;
/// `invalid`·`limit` 거절 뒤 다시 보내기까지 기다리는 시간(ms).
const REFUSED_RETRY_MS: f64 = 5000.0;
/// 잠깐의 임대 거절(`rate`·`store`) 뒤 다시 청하기까지(ms).
const LEASE_RETRY_MS: f64 = 3000.0;
/// 문서가 이미 쓰는 id 밑의 임대를 받으면 다시 청하는 횟수.
const LOW_GRANT_RETRIES: u8 = 2;
/// 받은 변경을 붙들어 두는 개수 상한(넘으면 resync).
const HELD_MAX: usize = 10_000;
/// 되돌리려고 잠깐 쓰는 id(서버 구간과 겹치지 않는 곳).
const SCRATCH_IDS: u64 = 1 << 52;

/// 지금은 저장본을 만들 수 없으니 잠시 뒤 다시 하라는 오류(호스트 `busy`와 같은 말).
pub const BUSY: &str = "busy";

/// 저장본의 보이는 차이(hidden `show`)를 문서에 반영하지 못해 시작하지 못했다는 오류의 접두어(`show-failed: …`).
/// 호스트는 이것을 보면 같은 바이트를 meta의 `hidden` 없이 다시 열어 시작한다(sec S1). Rust 쪽은 원래 바이트를
/// 들고 있지 않아 스스로 다시 열 수 없다.
pub const SHOW_FAILED: &str = "show-failed";

/// 서버가 연결마다 준 id 구간들.
#[derive(Clone, Debug, Default)]
struct IdPool {
    ranges: VecDeque<(u64, u64)>,
    biggest: u64,
    /// 빈손으로 돌아간 적이 있다.
    starved: bool,
}

impl IdPool {
    fn add(&mut self, from: u64, count: u64) {
        if count > 0 {
            self.ranges.push_back((from, from.saturating_add(count)));
            self.biggest = self.biggest.max(count);
        }
    }
    fn available(&self) -> u64 {
        self.ranges.iter().map(|(a, b)| b - a).sum()
    }
    fn is_low(&self) -> bool {
        self.available() < (self.biggest / 4).max(1)
    }
}

impl IdGen for IdPool {
    fn next_id(&mut self) -> Option<u64> {
        while let Some((a, b)) = self.ranges.front_mut() {
            if a < b {
                *a += 1;
                return Some(*a - 1);
            }
            self.ranges.pop_front();
        }
        self.starved = true;
        None
    }
}

/// 저장본 meta의 id 표를 문서 순서대로 내준다.
struct TableIds<'t>(std::slice::Iter<'t, u64>);

impl IdGen for TableIds<'_> {
    fn next_id(&mut self) -> Option<u64> {
        self.0.next().copied()
    }
}

/// 한 번의 [`Session::edited`] 결과.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edited {
    /// 바뀐 것이 없다.
    Nothing,
    /// 잡아서 보낼 묶음에 쌓았다.
    Sent,
    /// id를 기다린다: 편집은 문서에 남아 있고 임대가 오면 나간다(그동안 받은 변경은 붙든다).
    Waiting,
    /// 거절해 문서에서 되돌렸다(까닭은 `notices`).
    Reverted,
}

pub struct Session {
    /// 문서의 투영(확정 + 내 미확정 편집).
    pub st: HwpDoc,
    /// 서버가 확정한 상태.
    confirmed: HwpDoc,
    sc: SyncClient<HwpOp>,
    pub hist: History,
    pool: IdPool,
    read_only: bool,
    /// 보기 전용이 받은 변경 뒤 맞춤을 상태에만 반영했다(보내지 않았다). 편집하는 쪽이 같은 맞춤을 보내오므로
    /// 다음 변경을 받기 전에 확정 상태로 되돌리고 받은 뒤 다시 잡는다(맞춤이 두 번 들어가지 않게).
    view_fix: bool,
    /// 잡기가 이미 살핀 서식표 항목 수(키마다 새 항목만 본다). 상태를 갈거나 `k:`를 지우면 처음부터.
    info_seen: InfoSeen,
    /// 호스트로 보낼 메시지.
    outbox: Vec<Value>,
    /// 사용자에게 보일 안내.
    notices: Vec<String>,
    /// 개발자 경고(콘솔): 저장본 숨은 자료를 싣지·얹지 못한 까닭 등.
    warns: Vec<String>,
    /// resync를 청했다: 새 sync-state(reset)가 올 때까지 받지도 보내지도 않는다.
    resyncing: bool,
    /// 잡지 못한(id를 기다리는) 편집이 문서에 있다.
    waiting: bool,
    /// 그동안 받은 메시지.
    held: VecDeque<Value>,
    lease_out: bool,
    lease_denied: Option<String>,
    lease_retry_at: Option<f64>,
    lease_retried: bool,
    low_grants: u8,
    stale_at: Option<u64>,
    ops_cap: Option<usize>,
    hold_until: Option<f64>,
    /// 세션이 문서를 고쳤다(받은 변경·되돌리기·거절한 편집 되돌림): 편집기가 다시 조판해야 한다.
    touched: bool,
    /// 받은 변경·되돌리기를 따라 옮길 위치들(내 캐럿·남의 커서). 편집기가 채우고 읽는다.
    pub tracked: Vec<Pos>,
}

impl Session {
    /// 저장본(`rev`)으로 연 문서에서 시작한다. `meta.ids`가 있으면 방의 id를 그대로 쓴다.
    pub fn start(
        core: &mut DocumentCore,
        rev: u64,
        floor: Option<u64>,
        meta: &Value,
        read_only: bool,
    ) -> Result<Self, String> {
        let (st, warns) = open_with(core, meta)?;
        let mut sc = SyncClient::new(rev, 0);
        if let Some(f) = floor {
            sc.welcome_floor(f);
        }
        Ok(Session {
            confirmed: st.clone(),
            st,
            sc,
            hist: History::default(),
            pool: IdPool::default(),
            read_only,
            view_fix: false,
            info_seen: InfoSeen::default(),
            outbox: Vec::new(),
            notices: Vec::new(),
            warns,
            resyncing: false,
            waiting: false,
            held: VecDeque::new(),
            lease_out: false,
            lease_denied: None,
            lease_retry_at: None,
            lease_retried: false,
            low_grants: 0,
            stale_at: None,
            ops_cap: None,
            hold_until: None,
            touched: false,
            tracked: Vec::new(),
        })
    }

    pub fn rev(&self) -> u64 {
        self.sc.rev()
    }

    pub fn resyncing(&self) -> bool {
        self.resyncing
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    pub fn take_outbox(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.outbox)
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    pub fn take_warns(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warns)
    }

    /// 지난번 뒤로 세션이 문서를 고쳤는지(그러면 다시 조판한다).
    pub fn take_touched(&mut self) -> bool {
        std::mem::take(&mut self.touched)
    }

    /// 다시 시작하지 않는 sync-state(재접속 welcome): floor만 다시 잡는다. resync 중이면 무시한다.
    pub fn welcome(&mut self, floor: Option<u64>) {
        if let (false, Some(f)) = (self.resyncing, floor) {
            self.sc.welcome_floor(f);
        }
    }

    /// 새 저장본(`rev`)으로 다시 열었다(reset). 미확정 편집은 옛 확정 → 새 저장본의 차이 위로 옮겨 다시 얹는다.
    /// 얹지 못한 편집 수를 돌려준다(meta에 id 표가 없으면 id가 달라 모두 잃는다). 되돌리기 목록은 비운다.
    pub fn reset(
        &mut self,
        core: &mut DocumentCore,
        rev: u64,
        floor: Option<u64>,
        meta: &Value,
    ) -> Result<usize, String> {
        let pending = self.sc.reset(rev);
        if let Some(f) = floor {
            self.sc.welcome_floor(f);
        }
        let (mut st, warns) = open_with(core, meta)?;
        self.warns.extend(warns);
        let has_table = meta.get("ids").is_some_and(Value::is_array);
        let theirs = state_diff(&self.confirmed, &st);
        let (mine, _) = transform_seq(&pending, &theirs, false);
        self.confirmed = st.clone();
        let mut probe = st.clone();
        let fits = has_table && mine.iter().all(|op| probe.apply(op).is_ok());
        let lost = if fits {
            if !mine.is_empty() {
                apply_remote(&mut st, core, &mine)?;
            }
            0
        } else {
            pending.len()
        };
        self.st = st;
        self.info_seen = InfoSeen::default();
        self.touched = true;
        // 새 저장본에서 시작한다: 보기 전용 맞춤은 아래 settle이 다시 정한다.
        self.view_fix = false;
        if fits && !mine.is_empty() && !self.read_only {
            self.sc.local_edit(mine);
        }
        self.settle(core)?;
        self.hist = History::default();
        self.resyncing = false;
        self.waiting = false;
        self.held.clear();
        self.stale_at = None;
        self.ops_cap = None;
        self.hold_until = None;
        if lost > 0 {
            self.notices
                .push(format!("서버와 다시 맞추는 동안 편집 {lost}개를 잃었습니다."));
        }
        Ok(lost)
    }

    /// 호스트 메시지 하나(`collab-apply`·`collab-ids`·`collab-reject`).
    pub fn message(&mut self, core: &mut DocumentCore, m: &Value, now: f64) {
        let ty = m.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(kind) = ty.strip_prefix(PREFIX).and_then(|t| t.strip_prefix(':')) else {
            return;
        };
        match kind {
            "collab-apply" if self.waiting => {
                if self.held.len() >= HELD_MAX {
                    return self.resync("id를 기다리는 동안 받은 변경이 너무 많다");
                }
                self.held.push_back(m.clone());
            }
            "collab-apply" if !self.resyncing => self.apply_changes(core, m),
            "collab-reject" => self.on_reject(m, now),
            "collab-ids" => self.on_ids(core, m, now),
            _ => {}
        }
    }

    /// 명령이 끝났다: 문서가 상태와 달라진 만큼을 잡아 한 단계로 쌓는다(`merge`면 맨 위 단계에 합친다).
    pub fn edited(&mut self, core: &mut DocumentCore, merge: bool, now: f64) -> Edited {
        if self.read_only {
            return Edited::Nothing;
        }
        let r = capture_step_from(&mut self.st, core, &mut self.pool, &mut self.info_seen);
        let out = match r {
            Ok((ops, _)) if ops.is_empty() => Edited::Nothing,
            Ok((ops, inv)) => {
                if let Some(n) = ops.iter().map(op_bytes).find(|&n| n > MAX_BUNDLE_BYTES) {
                    // 서버가 받지 못할 크기(큰 그림): 그 편집을 되돌린다.
                    self.touched = true;
                    match apply_local(&mut self.st, core, &inv) {
                        Ok(_) => {
                            forget_new(&mut self.st, &ops, &inv);
                            self.info_seen = InfoSeen::default();
                            self.notices.push(format!(
                                "편집이 너무 커서({}KiB) 함께 쓸 수 없어 되돌렸습니다.",
                                n / 1024
                            ));
                            Edited::Reverted
                        }
                        Err(e) => {
                            self.resync(&format!("큰 편집을 되돌리지 못했다: {e}"));
                            Edited::Reverted
                        }
                    }
                } else {
                    self.hist.push(inv, merge);
                    self.sc.local_edit(ops);
                    Edited::Sent
                }
            }
            Err(_) if std::mem::take(&mut self.pool.starved) => {
                if let Some(why) = self.lease_denied.clone() {
                    self.drop_uncaptured(core, &why);
                    Edited::Reverted
                } else {
                    self.waiting = true;
                    if !self.lease_out && self.lease_retry_at.is_none() {
                        self.ask_lease();
                    }
                    Edited::Waiting
                }
            }
            Err(e) => {
                // 잡을 수 없는 편집(지원하지 않는 구조 변경 등): 문서가 상태와 갈라졌으니 서버 사본으로 다시 연다.
                self.resync(&format!("편집을 잡지 못했다: {e}"));
                Edited::Reverted
            }
        };
        if out != Edited::Waiting && self.waiting {
            self.waiting = false;
            self.release_held(core, now);
        }
        out
    }

    /// 내 맨 위 단계를 되돌린다(`redo`면 다시 한다). 한 것이 있으면 참.
    pub fn undo(&mut self, core: &mut DocumentCore, redo: bool) -> bool {
        if self.read_only || self.waiting {
            return false;
        }
        // 되돌리기 뒤 잡기는 서식표를 처음부터 본다(드문 일이라 값싸게 안전한 쪽).
        self.info_seen = InfoSeen::default();
        let r = if redo {
            self.hist.redo(&mut self.st, core, &mut self.pool)
        } else {
            self.hist.undo(&mut self.st, core, &mut self.pool)
        };
        match r {
            Ok(Some(s)) => {
                self.touched = true;
                shift(&mut self.tracked, &s.ops);
                self.sc.local_edit(s.ops);
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.resync(&format!("되돌리기를 반영하지 못했다: {e}"));
                false
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.read_only && self.hist.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        !self.read_only && self.hist.can_redo()
    }

    /// 보낼 것(다음 묶음, 미리 청할 임대)을 outbox에 쌓는다.
    pub fn pump(&mut self, now: f64) {
        if self.resyncing || self.read_only {
            return;
        }
        let retry_due = self.lease_retry_at.is_some_and(|t| now >= t);
        if retry_due {
            self.lease_retry_at = None;
        }
        let low = self.pool.is_low() && !self.lease_retried;
        if !self.lease_out
            && self.lease_denied.is_none()
            && self.lease_retry_at.is_none()
            && (retry_due || low)
        {
            self.ask_lease();
        }
        if self.hold_until.is_some_and(|t| now < t) {
            return;
        }
        self.hold_until = None;
        let cap = self.ops_cap.unwrap_or(MAX_BUNDLE_OPS);
        // 크기 상한 안에서 앞에서부터. 받는 쪽이 묶음 하나로 표를 키우는 칸 수 상한(`check_growth`)도 넘지 않게
        // 나눈다. 행·열 하나를 넣는 op 하나는 상한보다 작으니 늘 나눌 수 있다.
        let mut n = 0;
        let mut size = 0;
        let mut add: HashMap<&str, (usize, usize)> = HashMap::new();
        for op in self.sc.buffered().iter().take(cap) {
            size += op_bytes(op);
            if n > 0 && size > MAX_BUNDLE_BYTES {
                break;
            }
            if let HwpOp::Seq(KeyedSeq { key, op: SeqOp::Ins { .. } }) = op {
                let line = key.strip_prefix("rows:").map(|t| (t, true)).or_else(|| key.strip_prefix("cols:").map(|t| (t, false)));
                if let Some((t, row)) = line {
                    let e = add.entry(t).or_default();
                    if row { e.0 += 1 } else { e.1 += 1 }
                    let grown: usize = add.iter().map(|(t, &(r, c))| sent_growth(&self.st, t, r, c)).sum();
                    if n > 0 && grown > max_grow() {
                        break;
                    }
                }
            }
            n += 1;
        }
        if let Some(b) = self.sc.next_send_upto(n.max(1)) {
            self.outbox.push(json!({
                "type": format!("{PREFIX}:collab-changed"),
                "seq": b.seq,
                "region": "doc",
                "kind": "ops",
                "data": { "v": 1, "ops": wire_out(&b.ops) },
                "baseRev": b.base,
            }));
        }
    }

    /// 다음에 다시 볼 때까지(ms). 기다릴 것이 없으면 `None`.
    pub fn wake_in(&self, now: f64) -> Option<f64> {
        let at = [self.hold_until, self.lease_retry_at]
            .into_iter()
            .flatten()
            .reduce(f64::min)?;
        Some((at - now).max(0.0))
    }

    /// 서버가 확정한 문서의 바이트(열 때 형식, `hwpx`면 HWPX)와 저장본 meta(`ids`, 숨은 자료 `hidden`), 그 rev,
    /// 개발자 경고. 미확정 편집은 바이트에 들어가지 않는다. 숨은 자료를 다 싣지 못해도 저장은 보이는 문서로 한다.
    pub fn snapshot(&self, core: &DocumentCore, hwpx: bool) -> Result<(Vec<u8>, Value, u64, Vec<String>), String> {
        let export = |c: &DocumentCore| {
            if hwpx {
                c.export_hwpx_native()
            } else {
                c.export_hwp_native()
            }
            .map_err(|e| format!("저장: {e}"))
        };
        let reopen = |b: &[u8]| DocumentCore::from_bytes(b).map_err(|e| format!("다시 열기: {e}"));
        // 서버 사본을 기다리는 동안 문서는 받은 변경이 반쯤 반영됐을 수 있다: 저장하지 않고 다음에 다시 하게 한다.
        if self.resyncing {
            return Err(BUSY.into());
        }
        let mut bytes = export(core)?;
        let mut snap = reopen(&bytes)?;
        if self.waiting {
            // id를 기다리는(아직 잡지 못한) 편집은 문서에만 있다: 사본에서 먼저 걷어 내 상태와 맞춘다.
            let mut st = self.st.clone();
            let (_, inv) = capture_step(&mut st, &mut snap, &mut Counter(SCRATCH_IDS))?;
            apply_local(&mut st, &mut snap, &inv)?;
            bytes = export(&snap)?;
            snap = reopen(&bytes)?;
        }
        if self.st != self.confirmed {
            // 확정 상태로: 미확정 편집을 확정 상태에서 차례로 적용하며 만든 되돌림을 문서 사본에 반영한다.
            let mut probe = self.confirmed.clone();
            let mut inv = Vec::new();
            for op in self.sc.pending() {
                inv.splice(0..0, op.invert(&probe));
                probe.apply(&op).map_err(|e| e.to_string())?;
            }
            let mut st = self.st.clone();
            // 저장하고 다시 연 사본은 상태와 조금 다를 수 있다(HWPX는 빈 칸 문단의 모양 열쇠가 바뀐다). 되돌림은 문서가
            // 상태와 같다고 보고 맞추니, 상태 사본을 먼저 사본에 맞춘다(결정 34). 잃은 차이는 아래 `id_table`이 확정
            // 상태와 견주어 싣는다. HWP는 다시 연 사본이 상태와 같아 건너뛴다(문서 전체를 잡는 비용).
            if hwpx && !inv.is_empty() {
                capture_step(&mut st, &mut snap, &mut Counter(SCRATCH_IDS))?;
            }
            apply_remote(&mut st, &mut snap, &inv)?;
            bytes = export(&snap)?;
            snap = reopen(&bytes)?;
        }
        let (ids, carried, mut warns) = id_table(&self.confirmed, &mut snap)?;
        let mut meta = json!({ "ids": ids });
        if !hidden::attach(&mut meta, &carried, hidden::META_LIMIT) {
            warns.push(format!(
                "저장본 meta가 {}바이트를 넘어 숨은 자료(op {}개, 그림 {}개, 보이는 차이 {}개)를 싣지 않았다",
                hidden::META_LIMIT,
                carried.ops.len(),
                carried.bins.len(),
                carried.show.len()
            ));
        }
        Ok((bytes, meta, self.sc.rev(), warns))
    }

    // ───────────────────────────── 안쪽 ─────────────────────────────

    fn apply_changes(&mut self, core: &mut DocumentCore, m: &Value) {
        let Some(changes) = m.get("changes").and_then(Value::as_array) else {
            return;
        };
        // 되돌림·변경·겹친 개체 지우기는 쪽을 나누지 않고 반영한 뒤 끝에 한 번 나눈다(W3). 맞춤 잡기(settle)는
        // 그 뒤에: 쪽 나누기가 쪽 필드 값을 문서에 적고, 잡기가 그 문서를 본다.
        let mut applied = false;
        let batch = core.batch_mode;
        core.batch_mode = true;
        let r = self.take_changes(core, changes, &mut applied);
        core.batch_mode = batch;
        if applied && !batch {
            core.paginate();
        }
        if let Err(err) = r {
            return self.resync(&err);
        }
        // 반영 뒤 저장본 맞춤은 묶음 끝에 한 번(문서 전체를 잡는다): 모든 쪽이 같은 값을 낸다. 내 편집이 아니니
        // 되돌리기 목록은 그 위로 옮긴다.
        if applied {
            if let Err(err) = self.settle(core) {
                return self.resync(&err);
            }
        }
        if let Some(f) = m.get("floor").and_then(Value::as_u64) {
            self.sc.set_floor(f);
        }
    }

    /// [`Self::apply_changes`]의 반영 부분. 문서를 바꿨으면 `applied`를 세운다(실패해도 그 앞까지).
    fn take_changes(&mut self, core: &mut DocumentCore, changes: &[Value], applied: &mut bool) -> Result<(), String> {
        let mut embeds = false;
        // 한 메시지의 변경들은 서식 열쇠 기억을 함께 쓴다(결정 32).
        let mut keys = KeyMemo::default();
        if self.view_fix {
            let back = state_diff(&self.st, &self.confirmed);
            *applied = true;
            apply_remote(&mut self.st, core, &back).map_err(|err| format!("보기 전용 맞춤을 되돌리지 못했다: {err}"))?;
            shift(&mut self.tracked, &back);
            self.view_fix = false;
        }
        for c in changes {
            let rev = c.get("rev").and_then(Value::as_u64);
            let ops = c.pointer("/data/ops").cloned().and_then(wire_in);
            let (Some(rev), Some(ops)) = (rev, ops) else {
                return Err("호스트가 준 변경을 읽지 못했다".into());
            };
            let e = Entry {
                rev,
                base: c.get("baseRev").and_then(Value::as_u64).unwrap_or(0),
                own: c.get("own").and_then(Value::as_bool) == Some(true),
                ops,
            };
            let r = self.sc.receive(&e).map_err(|err| err.to_string())?;
            if r.own {
                self.stale_at = None;
                self.ops_cap = None;
            }
            for op in &r.confirmed {
                self.confirmed.apply(op).map_err(|err| format!("확정 상태에 반영하지 못했다: {err}"))?;
            }
            // 한 개체가 두 자리에 생기는 것은 확정 op가 개체를 넣을 때뿐이다: 그때만 확정 상태 전체를 센다.
            embeds |= r.confirmed.iter().any(|op| matches!(op, HwpOp::Text(t) if !obj_ids(&t.delta).is_empty()));
            if r.local.is_empty() {
                continue;
            }
            self.touched = true;
            // 실패한 반영도 문서를 일부 바꿨을 수 있다.
            *applied = true;
            check_growth(&self.st, &r.local).map_err(|err| format!("받은 변경을 반영하지 못했다: {err}"))?;
            apply_remote_keyed(&mut self.st, core, &r.local, &mut keys)
                .map_err(|err| format!("받은 변경을 반영하지 못했다: {err}"))?;
            shift(&mut self.tracked, &r.local);
            self.hist.rebase(&r.local);
        }
        if embeds {
            *applied |= self.drop_dup_objs(core)?;
        }
        Ok(())
    }

    /// 둘이 같은 개체를 함께 지운 뒤 함께 되돌리는 등 동시에 같은 개체를 다시 넣으면, 글 embed는 id로 같은 것을
    /// 가리지 않아 확정 상태에 한 개체가 두 자리에 생긴다. 확정 상태에서 뒤 자리를 지우는 op를 정해(모든 쪽이 같은
    /// 확정 상태에서 같은 op를 낸다 — 동시에 낸 같은 지우기는 서버에서 하나로 합쳐진다) 내 미확정 편집 위로 옮겨
    /// 반영하고 보낸다. 보기 전용은 보내지 못하니 남이 보낸 것을 기다린다. 반영했으면 `true`.
    fn drop_dup_objs(&mut self, core: &mut DocumentCore) -> Result<bool, String> {
        if self.read_only {
            return Ok(false);
        }
        let fix = dup_obj_fix(&self.confirmed);
        if fix.is_empty() {
            return Ok(false);
        }
        let (mut local, _) = transform_seq(&fix, &self.sc.pending(), false);
        // 이미 보낸(미확정) 고침 위로 옮기면 지울 것이 없다(retain만 남음): 빈 변경을 보내지 않는다.
        let idle = |o: &DOp| matches!(o, DOp::Retain { attrs: None, .. });
        local.retain(|op| !matches!(op, HwpOp::Text(t) if t.delta.ops().iter().all(idle)));
        if local.is_empty() {
            return Ok(false);
        }
        apply_remote(&mut self.st, core, &local).map_err(|e| format!("겹친 개체를 지우지 못했다: {e}"))?;
        shift(&mut self.tracked, &local);
        self.hist.rebase(&local);
        self.sc.local_edit(local);
        Ok(true)
    }

    /// 반영 뒤 맞춤을 잡아 보낸다(보기 전용은 상태에만).
    fn settle(&mut self, core: &mut DocumentCore) -> Result<(), String> {
        let fix = capture_step_from(&mut self.st, core, &mut self.pool, &mut self.info_seen).map(|(ops, _)| ops).map_err(|e| {
            self.pool.starved = false;
            format!("반영 뒤 맞춤을 잡지 못했다: {e}")
        })?;
        if !fix.is_empty() {
            shift(&mut self.tracked, &fix);
            self.hist.rebase(&fix);
            if self.read_only {
                self.view_fix = true;
            } else {
                self.sc.local_edit(fix);
            }
        }
        Ok(())
    }

    fn release_held(&mut self, core: &mut DocumentCore, now: f64) {
        while !self.waiting {
            let Some(m) = self.held.pop_front() else { break };
            self.message(core, &m, now);
        }
    }

    /// 잡지 못한 편집을 문서에서 지운다: 잠깐 쓰는 id로 잡은 뒤 곧바로 되돌린다.
    fn drop_uncaptured(&mut self, core: &mut DocumentCore, why: &str) {
        self.touched = true;
        let mut scratch = Counter(SCRATCH_IDS);
        let r = capture_step(&mut self.st, core, &mut scratch).and_then(|(ops, inv)| {
            apply_local(&mut self.st, core, &inv)?;
            forget_new(&mut self.st, &ops, &inv);
            self.info_seen = InfoSeen::default();
            Ok(())
        });
        match r {
            Ok(_) => self
                .notices
                .push(format!("명령을 실행하지 못했습니다: {why}")),
            Err(e) => self.resync(&format!("잡지 못한 편집을 지우지 못했다: {e}")),
        }
    }

    fn on_reject(&mut self, m: &Value, now: f64) {
        if self.resyncing {
            return;
        }
        let reason = m.get("reason").and_then(Value::as_str).unwrap_or("unknown");
        let seq = m.get("seq").and_then(Value::as_u64);
        let Some(out) = self.sc.resend().map(|b| (b.seq, b.ops.len())) else {
            return;
        };
        if seq.is_some_and(|s| s != out.0) {
            return;
        }
        match reason {
            "stale" => {
                let at = self.sc.rev();
                if self.stale_at == Some(at) {
                    self.stale_at = None;
                    return self.resync("같은 rev에서 stale 거절이 거듭됐다");
                }
                self.stale_at = Some(at);
                self.sc.requeue();
            }
            "invalid" | "limit" => {
                let cap = self.ops_cap.unwrap_or(MAX_BUNDLE_OPS).min(out.1);
                if cap <= 1 {
                    return self.resync(&format!("크기와 상관없이 거절됐다({reason})"));
                }
                self.sc.requeue();
                self.ops_cap = Some((cap / 2).max(1));
                self.hold_until = Some(now + REFUSED_RETRY_MS);
            }
            _ => self.resync(&format!("서버가 변경을 거절했다({reason})")),
        }
    }

    fn on_ids(&mut self, core: &mut DocumentCore, m: &Value, now: f64) {
        self.lease_out = false;
        let count = m.get("count").and_then(Value::as_u64).unwrap_or(0);
        if count == 0 {
            let code = m.get("code").and_then(Value::as_str).unwrap_or("unknown");
            let why = match code {
                "exhausted" => "문서에서 더 내줄 id가 없습니다".to_string(),
                "user-cap" => "이 문서에서 쓸 수 있는 id를 다 썼습니다".to_string(),
                "view-role" => "보기 전용입니다".to_string(),
                "min-from" => "문서의 id가 너무 커서 서버가 더 내줄 수 없습니다".to_string(),
                _ => m
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("서버가 id를 주지 않았습니다")
                    .chars()
                    .take(200)
                    .collect(),
            };
            let temporary = matches!(code, "rate" | "store");
            if temporary && !self.lease_retried {
                self.lease_retried = true;
                self.lease_retry_at = Some(now + LEASE_RETRY_MS);
            } else {
                if !temporary {
                    self.lease_denied = Some(why.clone());
                }
                if self.waiting {
                    self.drop_uncaptured(core, &why);
                    self.waiting = false;
                    self.release_held(core, now);
                }
            }
            return;
        }
        let Some(from) = m.get("from").and_then(Value::as_u64) else {
            return;
        };
        if from <= max_id(&self.st) {
            self.low_grants += 1;
            if self.low_grants <= LOW_GRANT_RETRIES {
                self.ask_lease();
            } else {
                let why = "서버가 문서가 이미 쓰는 id를 주었습니다".to_string();
                self.lease_denied = Some(why.clone());
                if self.waiting {
                    self.drop_uncaptured(core, &why);
                    self.waiting = false;
                    self.release_held(core, now);
                }
            }
            return;
        }
        self.low_grants = 0;
        self.pool.add(from, count);
        self.lease_denied = None;
        self.lease_retried = false;
        self.lease_retry_at = None;
        if self.waiting {
            // 붙든 편집을 다시 잡는다(또 모자라면 다시 기다린다).
            self.edited(core, false, now);
        }
    }

    fn ask_lease(&mut self) {
        let min_from = max_id(&self.st).min(u64::from(u32::MAX));
        self.lease_out = true;
        self.outbox.push(json!({
            "type": format!("{PREFIX}:collab-id-lease"),
            "n": LEASE,
            "minFrom": min_from,
        }));
    }

    /// 서버 사본으로 다시 열어 달라고 청한다. 새 sync-state(reset)까지 받지도 보내지도 않는다.
    fn resync(&mut self, why: &str) {
        if self.resyncing {
            return;
        }
        self.resyncing = true;
        self.outbox.push(json!({
            "type": format!("{PREFIX}:collab-resync"),
            "reason": why.chars().take(200).collect::<String>(),
        }));
        self.notices
            .push("동시 편집이 서버와 다시 맞추는 중입니다.".to_string());
    }
}

/// 레지스터에 null을 적는 op의 전송 꼴. `RegOp`의 `"v": null`은 받는 쪽에서 지우기(None)로 읽히므로
/// (캡션을 없앤 표·이름을 지운 칸 값이 지우기로 바뀌어 받는 쪽에 옛 값이 남는다) 이 표시로 바꿔 보낸다.
const WIRE_NULL: &str = "$null";

pub(crate) fn wire_out(ops: &[HwpOp]) -> Value {
    Value::Array(
        ops.iter()
            .map(|op| match op {
                HwpOp::Reg(RegOp { key, value: Some(Value::Null) }) => {
                    json!({ "t": "reg", "key": key, "v": { WIRE_NULL: 1 } })
                }
                op => serde_json::to_value(op).unwrap_or(Value::Null),
            })
            .collect(),
    )
}

pub(crate) fn wire_in(v: Value) -> Option<Vec<HwpOp>> {
    let mut ops = serde_json::from_value::<Vec<HwpOp>>(v).ok()?;
    for op in &mut ops {
        if let HwpOp::Reg(RegOp { value: Some(v), .. }) = op {
            if v.as_object().is_some_and(|o| o.len() == 1 && o.contains_key(WIRE_NULL)) {
                *v = Value::Null;
            }
        }
    }
    Some(ops)
}

fn op_bytes(op: &HwpOp) -> usize {
    serde_json::to_vec(op).map(|v| v.len()).unwrap_or(usize::MAX)
}

/// meta의 id 표(있으면)로 처음 상태를 만들고 숨은 자료(있으면)를 얹는다. 숨은 자료가 맞지 않으면 아무것도
/// 얹지 않고 경고만 남긴다(옛 meta·meta 없음과 같게 연다). 보이는 차이(`show`)는 상태 사본에서 검사를 마친 뒤
/// 문서에도 반영한다. 그 반영이나 반영 뒤 확인이 실패하면 문서가 반쯤 바뀌었을 수 있어 오류다(시작하지 않는다).
/// 저장 쪽([`id_table`])이 같은 바이트로 이 길을 이미 끝까지 확인했으니 meta가 조작됐거나 판이 다를 때만 난다.
fn open_with(core: &mut DocumentCore, meta: &Value) -> Result<(HwpDoc, Vec<String>), String> {
    let mut st = open_ids(core, meta)?;
    let mut warns = Vec::new();
    if let Some(h) = meta.get("hidden") {
        let laid = hidden::overlay(&mut st, &Keys::new(&core.document), h);
        match laid {
            Ok(l) => {
                if l.missing_bins > 0 {
                    warns.push(format!(
                        "{} {}개는 얹지 못했다(되돌리기로 그 그림을 살리지 못한다)",
                        hidden::LOST_BINS, l.missing_bins
                    ));
                }
                land_show(&mut st, core, &l.show).map_err(|e| format!("{SHOW_FAILED}: 저장본의 보이는 차이를 반영하지 못했다: {e}"))?;
            }
            Err(e) => warns.push(format!("저장본 숨은 자료를 쓰지 않았다: {e}")),
        }
    }
    Ok((st, warns))
}

/// 보이는 차이 `show`를 상태 `st`와 문서에 함께 반영하고, 문서를 다시 잡아 상태와 같은지 본다. 받는 쪽(실제
/// 문서)과 저장 쪽(버릴 사본)이 같은 길을 탄다. 다시 잡은 것 중 둘은 보지 않는다(받은 변경을 반영한 참가자와
/// 같은 처지다):
/// - 저장할 때 다시 재는 표 값: 파일에서 읽은 칸 줄 배치 때문에 다를 수 있다(알려진 편차, 상태 값을 쓴다).
/// - 누름틀 범위 속성만 바꾸는 글 op: 동시 편집이 만든 상태 중에는 문서가 담지 못하는 범위가 있다
///   ([`super::story::without_range_attrs`]). 받은 쪽들이 반영 뒤 맞춤으로 보내므로 그 rev 뒤 변경으로 온다.
fn land_show(st: &mut HwpDoc, core: &mut DocumentCore, show: &[HwpOp]) -> Result<(), String> {
    if show.is_empty() {
        return Ok(());
    }
    apply_remote(st, core, show)?;
    let again = capture(&mut st.clone(), core, &mut Counter(SCRATCH_IDS))?;
    // 서식 내용(`k:`) set은 보지 않는다: 잡기는 서식표 항목 중 상태에 없는 것을 모두 내는데, 숨은 자료가
    // 저장본 서식표에만 있는 서식을 지웠으면 그것이 다시 나온다(다음 잡기 때 남에게 보낸다).
    let fmt = |op: &HwpOp| hidden::op_key(op).starts_with(super::formats::K_PREFIX);
    match again.iter().find(|op| !hidden::settle_key(hidden::op_key(op)) && !range_only(op) && !fmt(op)) {
        Some(op) => Err(format!("반영한 문서가 상태와 다르다: {}", hidden::op_key(op))),
        None => Ok(()),
    }
}

/// 누름틀 범위 속성(`f`·`fe`·`lf`)만 바꾸는 글 op인가.
fn range_only(op: &HwpOp) -> bool {
    use super::story::{K_FIELD, K_FIELD_END, K_LINK_FMT};
    let HwpOp::Text(t) = op else { return false };
    t.delta.ops().iter().all(|o| match o {
        DOp::Retain { attrs, .. } => attrs
            .iter()
            .flat_map(|a| a.keys())
            .all(|k| [K_FIELD, K_FIELD_END, K_LINK_FMT].contains(&k.as_str())),
        _ => false,
    })
}

fn open_ids(core: &mut DocumentCore, meta: &Value) -> Result<HwpDoc, String> {
    match meta.get("ids").and_then(Value::as_array) {
        Some(a) => {
            let t: Vec<u64> = a
                .iter()
                .map(|v| v.as_u64().ok_or("meta.ids에 수가 아닌 값"))
                .collect::<Result<_, _>>()?;
            // 같은 id가 두 번이면 두 원소가 한 id를 갖고, 터무니없이 큰 id는 임대(minFrom)를 막는다. 쓰는 쪽
            // (`id_table`)은 방 id(u32 안, 서버 임대) 또는 `SCRATCH_IDS + 번호`만 쓴다.
            let mut seen = std::collections::HashSet::with_capacity(t.len());
            let ok = |id: u64| room_id(id) || (id > SCRATCH_IDS && id <= SCRATCH_IDS + t.len() as u64);
            if t.iter().any(|&id| !ok(id) || !seen.insert(id)) {
                return Err("저장본 meta.ids가 잘못됐다(0·겹침·범위 밖 id)".into());
            }
            open_state(core, &mut TableIds(t.iter()))
        }
        None => open_state(core, &mut Counter(0)),
    }
}

/// 방이 쓰는 id인가(0이 아니고 u32 안): 처음 연 쪽 번호와 서버 임대 구간은 u32를 넘지 않는다.
pub(crate) fn room_id(id: u64) -> bool {
    id != 0 && id <= u64::from(u32::MAX)
}

/// 상태가 쓰는 가장 큰 id(구역·개체·행·열). 임대를 청할 때 `minFrom`.
pub fn max_id(st: &HwpDoc) -> u64 {
    let seqs = st.seqs.values().flat_map(|s| s.0.iter().map(|e| e.0));
    let objs = st.text.0.values().flat_map(obj_ids);
    seqs.chain(objs).max().unwrap_or(0)
}

/// 저장본 meta의 id 표: `snap`(확정 상태로 만든 문서)을 처음 열 때 문서 순서로 뽑는 id마다 방의 id.
/// 저장본에 담기지 않는 숨은 자료(덮인 칸·지운 행과 개체가 남긴 값, 쓰지 않는 그림 자료: 되돌리기·칸 나누기로
/// 다시 드러날 수 있다)는 [`hidden::collect`]가 고른다. 그래도 확정 상태와 다른 것은 경고로 돌려준다(저장은
/// 보이는 문서로 한다 — 사용자의 파일 저장이 먼저다).
#[allow(clippy::type_complexity)]
pub fn id_table(live: &HwpDoc, snap: &mut DocumentCore) -> Result<(Vec<u64>, hidden::Carried, Vec<String>), String> {
    let fresh = open_state(snap, &mut Counter(0))?;
    let map = pair_ids(live, &fresh);
    let n = max_id(&fresh);
    let table: Vec<u64> = (1..=n)
        .map(|k| map.get(&k).copied().unwrap_or(SCRATCH_IDS + k))
        .collect();
    let again = open_state(snap, &mut TableIds(table.iter()))?;
    let keys = Keys::new(&snap.document);
    let mut carried = hidden::collect(&again, live, &keys);
    let mut warns = Vec::new();
    // 실은 것을 받는 쪽처럼 얹어 확정 상태가 되는지 본다(그림 자료는 저장본에서 만든다).
    let lay = |c: &hidden::Carried| {
        let mut m = json!({});
        hidden::attach(&mut m, c, usize::MAX);
        let mut probe = again.clone();
        m.get("hidden").map(|h| hidden::overlay(&mut probe, &keys, h)).transpose().map(|l| (probe, l))
    };
    // 저장본에만 있는 서식 지우기는 글이 그 서식을 쓰지 않아야 한다. HWPX가 서식 값을 잃은 저장본은 글이 그 서식을
    // 쓰고 show가 글을 고치므로, 보이는 차이를 재는 첫 얹기는 지우기를 빼고 한다(지우기는 show와 함께 다시 본다).
    let dropping = |op: &HwpOp| {
        matches!(op, HwpOp::Reg(r) if r.value.is_none() && r.key.starts_with(super::formats::K_PREFIX))
    };
    let kept_ops: Vec<HwpOp> = carried.ops.iter().filter(|op| !dropping(op)).cloned().collect();
    let first = if kept_ops.len() < carried.ops.len() && !carried.skipped.is_empty() {
        let mut c = hidden::Carried::default();
        c.ops = kept_ops.clone();
        c.bins = carried.bins.clone();
        lay(&c)
    } else {
        lay(&carried)
    };
    let mut same = false;
    let mut probe = match first {
        Ok((p, _)) => Some(p),
        Err(e) => {
            warns.push(format!("숨은 자료를 다시 얹지 못한다: {e}"));
            None
        }
    };
    // 저장본에 보이는데 확정 상태와 다른 것(HWPX가 잃는 값 등)은 보이는 차이로 싣는다. 받는 쪽 길(숨은 자료 얹기 →
    // 사본 검사 → 문서 반영 → 다시 잡기)을 이 버릴 사본으로 끝까지 돌려 확정 상태가 될 때만 싣는다.
    if let Some(base) = probe.as_ref().filter(|_| !carried.skipped.is_empty()) {
        carried.show = state_diff(base, live)
            .into_iter()
            .filter(|op| {
                let k = hidden::op_key(op);
                !k.starts_with(super::formats::K_PREFIX) && !k.starts_with("bin:")
            })
            .collect();
        // 받는 쪽이 거절할 만큼 보이는 표를 키우면 숨은 자료를 통째로 싣지 않는다(meta 한도를 넘을 때와 같다).
        // show를 반영한 상태는 확정 상태와 표가 같으니 `live`로 잰다.
        let added = hidden::show_growth(base, live, &carried.show);
        if added > hidden::max_show() {
            warns.push(format!(
                "보이는 차이가 보이는 표를 칸 {added}개 키워(상한 {}) 숨은 자료를 싣지 않았다",
                hidden::max_show()
            ));
            carried = hidden::Carried {
                skipped: std::mem::take(&mut carried.skipped),
                lost_bins: std::mem::take(&mut carried.lost_bins),
                ..Default::default()
            };
            probe = None;
        } else {
            // 저장본에 바이트가 없는 그림 자료는 어차피 싣지 못한다(따로 경고): 그것만 다른 것은 맞은 것으로 본다.
            let want = if carried.lost_bins.is_empty() {
                std::borrow::Cow::Borrowed(live)
            } else {
                let mut w = live.clone();
                for k in &carried.lost_bins {
                    w.reg.0.remove(k);
                }
                std::borrow::Cow::Owned(w)
            };
            let landed = lay(&carried).and_then(|(mut p, l)| {
                let show = l.map(|l| l.show).unwrap_or_default();
                land_show(&mut p, snap, &show)?;
                if same_but_formats(&p, &want) {
                    Ok(p)
                } else {
                    Err("확정 상태가 되지 않는다".into())
                }
            });
            match landed {
                Ok(p) => {
                    carried.skipped.clear();
                    probe = Some(p);
                    // 위에서 확정 상태와 견줬다(`want`는 잃은 그림 자료만 뺀 것: 잃은 것이 있으면 아래 확인을 하지 않는다).
                    same = true;
                }
                Err(e) => {
                    carried.show.clear();
                    // show 없이는 글이 쓰는 서식을 지울 수 없다: 지우기를 빼야 받는 쪽이 나머지 숨은 자료를 얹는다.
                    carried.ops = kept_ops;
                    warns.push(format!("보이는 차이 {}개를 싣지 못했다: {e}", carried.skipped.len()));
                }
            }
        }
    }
    if !carried.skipped.is_empty() {
        let head: Vec<&str> = carried.skipped.iter().take(5).map(String::as_str).collect();
        warns.push(format!(
            "저장본이 확정 상태와 다른 열쇠 {}개는 싣지 못했다(보이는 문서로 저장): {}",
            carried.skipped.len(),
            head.join(", ")
        ));
    }
    if !carried.lost_bins.is_empty() {
        warns.push(format!(
            "{} {}개는 싣지 못했다(되돌리기로 그 그림을 살리지 못한다)",
            hidden::LOST_BINS,
            carried.lost_bins.len()
        ));
    }
    match probe {
        // 서식 내용(`k:`)도 확정 상태 것은 다 있어야 한다: 늦게 온 쪽이 숨은 글의 서식을 찾지 못하면 갈라진다.
        // 저장본 서식표에만 있는 것(쓰지 않는 남은 서식)은 더 있어도 된다(내용이 이름이라 무해하다).
        Some(probe) if carried.skipped.is_empty() && carried.lost_bins.is_empty() => {
            let lacking: Vec<&str> = live
                .reg
                .0
                .iter()
                .filter(|(k, v)| k.starts_with(super::formats::K_PREFIX) && probe.reg.0.get(*k) != Some(*v))
                .map(|(k, _)| k.as_str())
                .take(5)
                .collect();
            if !(same || same_but_formats(&probe, live)) || !lacking.is_empty() {
                warns.push(format!("저장본과 숨은 자료로 확정 상태를 만들지 못했다: {}", lacking.join(", ")))
            }
        }
        _ => {}
    }
    Ok((table, carried, warns))
}

/// 보내지 않고 되돌린 편집 `ops`가 새로 넣은 남겨 두는 값(`k:`·`bin:`·`o:`, [`kept_key`])을 상태에서 지운다.
/// 되돌림 `inv`는 그 지우기를 빼므로(보낸 편집은 남이 그 값을 쓸 수 있다) 따로 지운다. 새로 넣은 것 = `ops`가
/// 정했고 `inv`에 그 열쇠가 없다(있던 값을 바꿨으면 `inv`가 옛 값으로 되돌린다). 남기면 상태가 확정 상태와
/// 어긋나고, 같은 서식을 다시 쓸 때 `k:`를 보내지 않는다.
fn forget_new(st: &mut HwpDoc, ops: &[HwpOp], inv: &[HwpOp]) {
    let restored: std::collections::HashSet<&str> = inv
        .iter()
        .filter_map(|op| match op {
            HwpOp::Reg(r) => Some(r.key.as_str()),
            _ => None,
        })
        .collect();
    for op in ops {
        if let HwpOp::Reg(r) = op {
            if r.value.is_some() && kept_key(&r.key) && !restored.contains(r.key.as_str()) {
                st.reg.0.remove(&r.key);
            }
        }
    }
}

/// 서식 내용(`k:`)은 문서가 쓰지 않는 것도 남아 있을 수 있어 빼고 비교한다(내용이 이름이라 무해하다).
/// `canon()` 비교와 같다(빈 스토리·빈 목록은 없는 것과 같다). 상태를 복제하지 않고 함께 걷는다.
fn same_but_formats(a: &HwpDoc, b: &HwpDoc) -> bool {
    fn texts(d: &HwpDoc) -> impl Iterator<Item = (&String, &Delta)> {
        d.text.0.iter().filter(|(_, t)| !t.is_empty())
    }
    fn regs(d: &HwpDoc) -> impl Iterator<Item = (&String, &Value)> {
        d.reg.0.iter().filter(|(k, _)| !k.starts_with(super::formats::K_PREFIX))
    }
    fn seqs(d: &HwpDoc) -> impl Iterator<Item = (&String, &craft_collab_ot::seq::SeqDoc)> {
        d.seqs.iter().filter(|(_, s)| !s.0.is_empty())
    }
    let same = regs(a).eq(regs(b)) && seqs(a).eq(seqs(b)) && texts(a).eq(texts(b));
    #[cfg(test)]
    {
        let strip = |d: &HwpDoc| {
            let mut d = d.clone();
            d.reg.0.retain(|k, _| !k.starts_with(super::formats::K_PREFIX));
            d.canon()
        };
        assert_eq!(same, strip(a) == strip(b), "복제 없는 비교가 canon 비교와 다르다");
    }
    same
}

/// 같은 모양의 두 상태에서 `fresh id -> live id` 짝. 구역 차례, 스토리의 개체 차례, 표의 행·열 차례, 개체 속
/// 스토리를 따라간다.
fn pair_ids(live: &HwpDoc, fresh: &HwpDoc) -> BTreeMap<u64, u64> {
    let mut map = BTreeMap::new();
    let mut stories = Vec::new();
    for (f, l) in fresh.seq_ids(SECS).into_iter().zip(live.seq_ids(SECS)) {
        map.insert(f, l);
        stories.push((body_key(f), body_key(l)));
    }
    while let Some((fk, lk)) = stories.pop() {
        for (f, l) in obj_ids(&fresh.story(&fk))
            .into_iter()
            .zip(obj_ids(&live.story(&lk)))
        {
            map.insert(f, l);
            let pre = inner_key(f, "");
            for k in fresh.text.0.range(pre.clone()..).map(|(k, _)| k).take_while(|k| k.starts_with(&pre)) {
                stories.push((k.clone(), inner_key(l, &k[pre.len()..])));
            }
            let pairs = |key: fn(u64) -> String| -> Vec<(u64, u64)> {
                fresh
                    .seq_ids(&key(f))
                    .into_iter()
                    .zip(live.seq_ids(&key(l)))
                    .collect()
            };
            let (rows, cols) = (pairs(rows_key), pairs(cols_key));
            for &(fr, lr) in &rows {
                map.insert(fr, lr);
                for &(fc, lc) in &cols {
                    let k = cell_key(fr, fc);
                    if fresh.text.0.contains_key(&k) {
                        stories.push((k, cell_key(lr, lc)));
                    }
                }
            }
            for (fc, lc) in cols {
                map.insert(fc, lc);
            }
        }
    }
    map
}

/// 글 스토리들(열쇠 순서, 앞에서부터)에서 이미 나온 개체 embed를 지우는 op 열. 겹침이 없으면 빈 열.
fn dup_obj_fix(st: &HwpDoc) -> Vec<HwpOp> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (key, d) in &st.text.0 {
        let mut fix = Delta::new();
        let mut hit = false;
        for op in d.ops() {
            let id = match op {
                DOp::Insert { ins: Insert::Embed(v), .. } => v.get("o").and_then(Value::as_u64),
                _ => None,
            };
            if id.is_some_and(|id| !seen.insert(id)) {
                fix.push(DOp::Delete(op.len()));
                hit = true;
            } else {
                fix.push(DOp::Retain { n: op.len(), attrs: None });
            }
        }
        if hit {
            out.push(text_op(key, fix.chop()));
        }
    }
    out
}

/// `from`을 `to`로 만드는 op 열(같은 id는 같은 것이라고 본다).
pub fn state_diff(from: &HwpDoc, to: &HwpDoc) -> Vec<HwpOp> {
    let mut out = Vec::new();
    for (k, v) in &to.reg.0 {
        if from.reg.0.get(k) != Some(v) {
            out.push(HwpOp::Reg(RegOp::set(k.clone(), v.clone())));
        }
    }
    let keys: std::collections::BTreeSet<&String> =
        from.seqs.keys().chain(to.seqs.keys()).collect();
    for key in keys {
        // 같은 목록은 건너뛴다(큰 표의 행 목록을 원소마다 훑지 않게).
        if from.seqs.get(key).map(|s| &s.0) == to.seqs.get(key).map(|s| &s.0) {
            continue;
        }
        let mut cur: Vec<(u64, Value)> = from.seqs.get(key).map(|s| s.0.clone()).unwrap_or_default();
        let want: Vec<(u64, Value)> = to.seqs.get(key).map(|s| s.0.clone()).unwrap_or_default();
        let wanted: std::collections::HashMap<u64, &Value> = want.iter().map(|(id, v)| (*id, v)).collect();
        let mut ops = Vec::new();
        // 없어진 것과 값이 바뀐 것을 뒤에서부터 지운다.
        for i in (0..cur.len()).rev() {
            if wanted.get(&cur[i].0) != Some(&&cur[i].1) {
                ops.push(SeqOp::Del { i, id: cur[i].0 });
                cur.remove(i);
            }
        }
        for (i, w) in want.iter().enumerate() {
            if cur.get(i) == Some(w) {
                continue;
            }
            match cur.iter().position(|c| c == w) {
                Some(j) => {
                    ops.push(SeqOp::Mov { id: w.0, from: j, to: i });
                    let e = cur.remove(j);
                    cur.insert(i, e);
                }
                None => {
                    ops.push(SeqOp::Ins { i, id: w.0, v: w.1.clone() });
                    cur.insert(i, w.clone());
                }
            }
        }
        out.extend(ops.into_iter().map(|op| {
            HwpOp::Seq(KeyedSeq {
                key: key.clone(),
                op,
            })
        }));
    }
    let keys: std::collections::BTreeSet<&String> =
        from.text.0.keys().chain(to.text.0.keys()).collect();
    for key in keys {
        if from.text.0.get(key) == to.text.0.get(key) {
            continue;
        }
        let (a, b) = (from.story(key), to.story(key));
        if a != b {
            out.push(text_op(key, a.diff(&b)));
        }
    }
    for k in from.reg.0.keys() {
        if !to.reg.0.contains_key(k) {
            out.push(HwpOp::Reg(RegOp::del(k.clone())));
        }
    }
    out
}

#[cfg(test)]
mod tests;
