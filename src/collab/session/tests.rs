use serde_json::{json, Value};

use super::*;
use crate::collab::object::tests::png;

/// 서버 순서 OT 서버 흉내: 받은 묶음을 차례로 적고, 참가자마다 아직 못 받은 항목을 `collab-apply`로 준다.
struct Hub {
    log: Vec<(u64, usize, Value)>, // (baseRev, 보낸 쪽, 묶음 메시지)
    seen: Vec<usize>,
    /// 임대 청을 곧바로 들어준다.
    grant: bool,
}

struct Peer {
    core: DocumentCore,
    s: Session,
}

fn doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core.insert_text_native(0, 0, 0, "첫째 문단").unwrap();
    core.split_paragraph_native(0, 0, 5, None).unwrap();
    core.insert_text_native(0, 1, 0, "둘째 문단").unwrap();
    core
}

fn peer(core: DocumentCore, rev: u64, meta: &Value, read_only: bool) -> Peer {
    let mut core = core;
    let s = Session::start(&mut core, rev, Some(rev), meta, read_only).expect("시작");
    Peer { core, s }
}

fn lease(p: &mut Peer, from: u64) {
    p.s.message(
        &mut p.core,
        &json!({ "type": "hwpcraft:collab-ids", "from": from, "count": LEASE }),
        0.0,
    );
}

impl Hub {
    fn new(n: usize) -> Self {
        Hub { log: Vec::new(), seen: vec![0; n], grant: true }
    }

    /// 보낼 것을 받아 적는다. 묶음이 아닌 메시지는 돌려준다.
    fn collect(&mut self, c: usize, p: &mut Peer) -> Vec<Value> {
        p.s.pump(0.0);
        let mut other = Vec::new();
        for m in p.s.take_outbox() {
            if m["type"] == "hwpcraft:collab-id-lease" && self.grant {
                let from = (c as u64 + 1) * 1_000_000 + self.log.len() as u64 * 10_000;
                p.s.message(
                    &mut p.core,
                    &json!({ "type": "hwpcraft:collab-ids", "from": from, "count": LEASE }),
                    0.0,
                );
            } else if m["type"] == "hwpcraft:collab-changed" {
                assert_eq!(m["kind"], "ops");
                assert_eq!(m["region"], "doc");
                self.log.push((m["baseRev"].as_u64().unwrap(), c, m));
            } else {
                other.push(m);
            }
        }
        other
    }

    fn deliver(&mut self, c: usize, p: &mut Peer) {
        let from = self.seen[c];
        if from == self.log.len() {
            return;
        }
        let changes: Vec<Value> = self.log[from..]
            .iter()
            .enumerate()
            .map(|(i, (base, who, m))| {
                json!({ "rev": from + i + 1, "baseRev": base, "own": *who == c, "seq": m["seq"], "data": m["data"] })
            })
            .collect();
        self.seen[c] = self.log.len();
        p.s.message(
            &mut p.core,
            &json!({ "type": "hwpcraft:collab-apply", "changes": changes }),
            0.0,
        );
    }

    fn settle(&mut self, peers: &mut [&mut Peer]) {
        for _ in 0..20 {
            for (c, p) in peers.iter_mut().enumerate() {
                let other = self.collect(c, p);
                assert!(other.is_empty(), "뜻밖의 메시지 {other:?}");
            }
            for (c, p) in peers.iter_mut().enumerate() {
                self.deliver(c, p);
            }
            if peers.iter().all(|p| !p.s.sc.has_pending()) && self.seen.iter().all(|&s| s == self.log.len()) {
                break;
            }
        }
        let first = peers[0].s.st.canon();
        for p in peers.iter() {
            assert_eq!(p.s.st.canon(), first, "상태가 모이지 않았다");
            let d = state_diff(&p.s.confirmed, &p.s.st);
            assert!(d.is_empty(), "확정 상태가 문서 상태와 다르다: {d:?}");
        }
    }
}

/// 내보낸 묶음만.
fn changed(p: &mut Peer) -> Vec<Value> {
    p.s.pump(0.0);
    p.s.take_outbox()
        .into_iter()
        .filter(|m| m["type"] == "hwpcraft:collab-changed")
        .collect()
}

fn texts(core: &DocumentCore) -> Vec<String> {
    core.document.sections[0]
        .paragraphs
        .iter()
        .map(|p| p.text.clone())
        .collect()
}

fn pictures(core: &DocumentCore) -> usize {
    core.document.sections[0]
        .paragraphs
        .iter()
        .flat_map(|p| p.controls.iter())
        .filter(|c| matches!(c, crate::model::control::Control::Picture(_)))
        .count()
}

/// 묶음은 `kind:'ops'` 봉투로 나가고 두 쪽이 모인다. 되돌리기도 묶음으로 나간다.
#[test]
fn two_peers_exchange_through_host_messages() {
    let (mut a, mut b) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, false));
    let mut hub = Hub::new(2);
    a.core.insert_text_native(0, 0, 0, "가").unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
    b.core.insert_text_native(0, 1, 0, "나").unwrap();
    assert_eq!(b.s.edited(&mut b.core, false, 0.0), Edited::Sent);
    hub.settle(&mut [&mut a, &mut b]);
    assert_eq!(texts(&b.core), ["가첫째 문단", "나둘째 문단"]);
    assert!(a.s.undo(&mut a.core, false));
    hub.settle(&mut [&mut a, &mut b]);
    assert_eq!(texts(&b.core), ["첫째 문단", "나둘째 문단"]);
}

/// 새 개체는 id가 있어야 나간다: 없으면 문서에 남긴 채 임대를 청하고 받은 변경을 붙든다. 임대가 오면 한 번만 나간다.
#[test]
fn an_object_waits_for_ids_and_goes_out_once() {
    let (mut a, mut b) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, false));
    let mut hub = Hub::new(2);
    hub.grant = false;
    a.core
        .insert_picture_native(0, 0, 1, &[], &png(3), 3000, 2000, 2, 2, "png", "그림", None, None)
        .unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Waiting);
    let asked = hub.collect(0, &mut a);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["type"], "hwpcraft:collab-id-lease");
    assert!(asked[0]["minFrom"].as_u64().unwrap() >= max_id(&a.s.st));
    // 그동안 남의 편집이 오면 붙든다.
    b.core.insert_text_native(0, 1, 0, "남").unwrap();
    b.s.edited(&mut b.core, false, 0.0);
    hub.collect(1, &mut b);
    hub.deliver(0, &mut a);
    assert_eq!(texts(&a.core)[1], "둘째 문단", "id를 기다리는 동안 받은 변경은 붙든다");
    // 또 편집해도 기다린다.
    a.core.insert_text_native(0, 0, 0, "앞").unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Waiting);
    assert!(hub.collect(0, &mut a).is_empty(), "임대는 한 번만 청한다");
    lease(&mut a, 10_000);
    hub.grant = true;
    assert!(!a.s.waiting());
    assert_eq!(texts(&a.core)[1], "남둘째 문단", "붙든 변경이 들어왔다");
    hub.settle(&mut [&mut a, &mut b]);
    assert_eq!(pictures(&b.core), 1);
    assert_eq!(texts(&b.core)[0], "앞첫째 문단");
    let sent = hub.log.iter().filter(|(_, who, _)| *who == 0).count();
    assert!(sent >= 1);
    let pics: usize = hub
        .log
        .iter()
        .filter(|(_, who, _)| *who == 0)
        .map(|(_, _, m)| m["data"]["ops"].to_string().matches("\"o\":").count())
        .sum();
    assert!(pics >= 1);
}

/// 임대가 영구 거절되면 기다리던 편집은 문서에서 지워지고 안내가 뜬다.
#[test]
fn a_denied_lease_drops_the_waiting_edit() {
    let mut a = peer(doc(), 0, &Value::Null, false);
    a.core
        .insert_picture_native(0, 0, 1, &[], &png(3), 3000, 2000, 2, 2, "png", "그림", None, None)
        .unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Waiting);
    a.s.message(
        &mut a.core,
        &json!({ "type": "hwpcraft:collab-ids", "from": 0, "count": 0, "code": "exhausted", "error": "x" }),
        0.0,
    );
    assert_eq!(pictures(&a.core), 0);
    assert!(!a.s.waiting());
    assert!(a.s.take_notices().iter().any(|n| n.contains("id")));
    assert!(capture(&mut a.s.st.clone(), &mut a.core, &mut Counter(SCRATCH_IDS)).unwrap().is_empty());
}

/// 서버 변경 한도를 넘는 그림은 넣지 않고 되돌린다(조용히 빠지지 않고 안내가 뜬다).
#[test]
fn a_picture_over_the_change_limit_is_reverted() {
    let mut a = peer(doc(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    // 압축이 안 되는 큰 그림.
    let mut seed = 7u32;
    let img = image::RgbImage::from_fn(700, 700, |_, _| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let b = seed.to_le_bytes();
        image::Rgb([b[1], b[2], b[3]])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    let big = out.into_inner();
    assert!(big.len() > MAX_BUNDLE_BYTES);
    a.core
        .insert_picture_native(0, 0, 1, &[], &big, 3000, 2000, 700, 700, "png", "큰 그림", None, None)
        .unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Reverted);
    assert_eq!(pictures(&a.core), 0);
    assert!(a.s.take_notices().iter().any(|n| n.contains("너무 커서")));
    a.s.pump(0.0);
    assert!(a.s.take_outbox().iter().all(|m| m["type"] != "hwpcraft:collab-changed"));
    assert!(!a.s.can_undo());
}

/// 저장본은 확정 상태로 만든다(나가 있는 내 편집은 빠진다). 그 바이트와 meta로 연 쪽은 확정 상태와 같고 그 뒤 변경을 받는다.
#[test]
fn a_snapshot_holds_the_confirmed_state_and_a_late_joiner_follows() {
    let (mut a, mut b) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, false));
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(3);
    a.core.create_table_native(0, 0, 2, 2, 2).unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
    b.core
        .insert_picture_native(0, 1, 0, &[], &png(5), 3000, 2000, 2, 2, "png", "그림", None, None)
        .unwrap();
    b.s.edited(&mut b.core, false, 0.0);
    hub.settle(&mut [&mut a, &mut b]);
    // a의 확정되지 않은 편집.
    a.core.insert_text_native(0, 0, 0, "미확정").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    hub.collect(0, &mut a);
    let (bytes, meta, rev) = a.s.snapshot(&a.core, false).unwrap();
    assert_eq!(rev, a.s.rev());
    let mut c = peer(DocumentCore::from_bytes(&bytes).unwrap(), rev, &meta, false);
    assert!(same_but_formats(&c.s.st, &a.s.confirmed), "저장본으로 연 상태 = 확정 상태");
    assert!(!texts(&c.core)[0].contains("미확정"));
    hub.seen[2] = rev as usize;
    lease(&mut c, 30_000);
    hub.settle(&mut [&mut a, &mut b, &mut c]);
    assert_eq!(texts(&c.core), texts(&a.core));
    assert!(texts(&c.core)[0].contains("미확정"));
    // 늦게 온 쪽의 편집도 남에게 간다(표 칸 글).
    c.core.insert_text_native(0, 1, 0, "셋").unwrap();
    c.s.edited(&mut c.core, false, 0.0);
    hub.settle(&mut [&mut a, &mut b, &mut c]);
    assert_eq!(texts(&a.core), texts(&c.core));
}

/// HWPX로 연 문서의 저장본은 HWPX다.
#[test]
fn a_snapshot_keeps_the_format() {
    let mut core = doc();
    let hwpx = core.export_hwpx_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&hwpx).unwrap(), 0, &Value::Null, false);
    a.core.insert_text_native(0, 0, 0, "가").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    let (bytes, _, _) = a.s.snapshot(&a.core, true).unwrap();
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    let _ = &mut core;
}

/// reset: 다시 연 저장본 위에 미확정 편집이 한 번만 다시 얹힌다. 되돌리기 목록은 비운다.
#[test]
fn a_reset_lays_pending_edits_on_the_reloaded_document_once() {
    let (mut a, mut b) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, false));
    let mut hub = Hub::new(2);
    b.core.insert_text_native(0, 0, 0, "B").unwrap();
    b.s.edited(&mut b.core, false, 0.0);
    hub.settle(&mut [&mut a, &mut b]);
    // 서버에 b의 편집이 하나 더 확정되고, a는 그것을 못 받은 채 미확정 편집을 쥔다(나가 있음 + 쌓임).
    b.core.insert_text_native(0, 1, 0, "C").unwrap();
    b.s.edited(&mut b.core, false, 0.0);
    hub.collect(1, &mut b);
    hub.deliver(1, &mut b);
    a.core.insert_text_native(0, 0, 3, "가").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    assert_eq!(changed(&mut a).len(), 1);
    a.core.insert_text_native(0, 1, 2, "나").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    assert!(a.s.can_undo());
    let (bytes, meta, rev) = b.s.snapshot(&b.core, false).unwrap();
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let lost = a.s.reset(&mut core, rev, Some(rev), &meta).unwrap();
    a.core = core;
    assert_eq!(lost, 0);
    assert!(!a.s.can_undo());
    assert_eq!(texts(&a.core), ["B첫째가 문단", "C둘째나 문단"]);
    hub.seen[0] = rev as usize;
    hub.settle(&mut [&mut a, &mut b]);
    assert_eq!(texts(&b.core), ["B첫째가 문단", "C둘째나 문단"]);
}

/// rev 건너뜀은 resync를 청하고, 그 뒤로는 reset까지 받지도 보내지도 않는다.
#[test]
fn a_gap_asks_for_a_resync() {
    let mut a = peer(doc(), 0, &Value::Null, false);
    a.s.message(
        &mut a.core,
        &json!({ "type": "hwpcraft:collab-apply", "changes": [{ "rev": 3, "baseRev": 0, "data": { "v": 1, "ops": [] } }] }),
        0.0,
    );
    let out = a.s.take_outbox();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["type"], "hwpcraft:collab-resync");
    assert!(a.s.resyncing());
    a.core.insert_text_native(0, 0, 0, "가").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    a.s.pump(0.0);
    assert!(a.s.take_outbox().is_empty(), "resync 중에는 보내지 않는다");
}

/// `stale`은 지금 rev에서 다시 내고, 같은 rev에서 거듭되면 resync. 다른 거절은 곧바로 resync.
#[test]
fn stale_is_sent_again_then_resyncs() {
    let mut a = peer(doc(), 0, &Value::Null, false);
    a.core.insert_text_native(0, 0, 0, "가").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    let m = changed(&mut a).remove(0);
    let stale = json!({ "type": "hwpcraft:collab-reject", "seq": m["seq"], "region": "doc", "reason": "stale" });
    a.s.message(&mut a.core, &stale, 0.0);
    let again = changed(&mut a);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0]["type"], "hwpcraft:collab-changed");
    assert_eq!(again[0]["data"], m["data"]);
    let stale2 = json!({ "type": "hwpcraft:collab-reject", "seq": again[0]["seq"], "region": "doc", "reason": "stale" });
    a.s.message(&mut a.core, &stale2, 0.0);
    assert_eq!(a.s.take_outbox()[0]["type"], "hwpcraft:collab-resync");

    let mut b = peer(doc(), 0, &Value::Null, false);
    b.core.insert_text_native(0, 0, 0, "가").unwrap();
    b.s.edited(&mut b.core, false, 0.0);
    let m = changed(&mut b).remove(0);
    b.s.message(
        &mut b.core,
        &json!({ "type": "hwpcraft:collab-reject", "seq": m["seq"], "region": "doc", "reason": "role" }),
        0.0,
    );
    assert_eq!(b.s.take_outbox()[0]["type"], "hwpcraft:collab-resync");
}

/// `limit` 거절은 잠시 뒤 묶음을 반으로 줄여 다시 낸다.
#[test]
fn limit_halves_the_bundle_after_a_pause() {
    let mut a = peer(doc(), 0, &Value::Null, false);
    for i in 0..4 {
        a.core.insert_text_native(0, 0, i, "가").unwrap();
        a.s.edited(&mut a.core, false, 0.0);
    }
    let m = changed(&mut a).remove(0);
    let n = m["data"]["ops"].as_array().unwrap().len();
    assert!(n >= 4);
    a.s.message(
        &mut a.core,
        &json!({ "type": "hwpcraft:collab-reject", "seq": m["seq"], "region": "doc", "reason": "limit" }),
        0.0,
    );
    a.s.pump(1000.0);
    assert!(a.s.take_outbox().iter().all(|m| m["type"] != "hwpcraft:collab-changed"), "잠시 기다린다");
    assert!(a.s.wake_in(1000.0).is_some());
    a.s.pump(REFUSED_RETRY_MS + 1.0);
    let again: Vec<Value> = a.s.take_outbox().into_iter().filter(|m| m["type"] == "hwpcraft:collab-changed").collect();
    assert_eq!(again[0]["data"]["ops"].as_array().unwrap().len(), n / 2);
}

/// 보기 전용: 편집·임대·묶음을 보내지 않고 남의 편집은 받는다. 저장본은 만든다.
#[test]
fn a_read_only_peer_sends_nothing_but_follows() {
    let (mut a, mut r) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, true));
    let mut hub = Hub::new(2);
    r.core.insert_text_native(0, 0, 0, "몰래").unwrap();
    assert_eq!(r.s.edited(&mut r.core, false, 0.0), Edited::Nothing);
    assert!(!r.s.undo(&mut r.core, false));
    r.s.pump(0.0);
    assert!(r.s.take_outbox().is_empty(), "보기 전용은 아무것도 보내지 않는다");
    // (편집기는 보기 전용에서 명령을 막으므로 위 편집은 생기지 않는다: 여기서는 지운다.)
    r.core.delete_text_native(0, 0, 0, 2).unwrap();
    a.core.insert_text_native(0, 0, 0, "가").unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    hub.settle(&mut [&mut a, &mut r]);
    assert_eq!(texts(&r.core), texts(&a.core));
    assert!(r.s.snapshot(&r.core, false).is_ok());
}

/// 상태 차분은 `from`을 `to`로 만든다(구역·표 행·글·레지스터).
#[test]
fn state_diff_turns_one_state_into_the_other() {
    let mut a = peer(doc(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    let before = a.s.st.clone();
    a.core.create_table_native(0, 0, 2, 2, 2).unwrap();
    a.core.insert_text_native(0, 1, 0, "글").unwrap();
    a.core.set_page_def_native(0, r#"{"marginLeft":5000}"#).unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    a.core.delete_text_native(0, 1, 0, 1).unwrap();
    a.s.edited(&mut a.core, false, 0.0);
    for (from, to) in [(&before, &a.s.st), (&a.s.st, &before)] {
        let mut x = from.clone();
        for op in state_diff(from, to) {
            x.apply(&op).unwrap();
        }
        assert_eq!(x.canon(), to.canon());
    }
}

/// 레지스터 null 값(캡션 없음 등)은 지우기로 바뀌지 않고 null로 건너간다.
#[test]
fn a_null_register_value_crosses_the_wire() {
    let ops = vec![HwpOp::Reg(RegOp::set("t:1:cap", Value::Null)), HwpOp::Reg(RegOp::del("t:1:x"))];
    assert_eq!(wire_in(wire_out(&ops)).unwrap(), ops);
}
