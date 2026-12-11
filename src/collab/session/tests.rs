use serde_json::{json, Value};

use super::*;
use crate::collab::object::tests::png;
use crate::collab::table::MAX_NEST;
use craft_collab_ot::text::Delta;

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

/// 본문 표 칸 글(표마다 칸 순서대로).
fn cell_texts(core: &DocumentCore) -> Vec<String> {
    let mut out = Vec::new();
    for p in &core.document.sections[0].paragraphs {
        for c in &p.controls {
            if let crate::model::control::Control::Table(t) = c {
                for cell in &t.cells {
                    out.push(cell.paragraphs.iter().map(|q| q.text.as_str()).collect::<Vec<_>>().join("\n"));
                }
            }
        }
    }
    out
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

/// 되돌려 보내지 않은 편집(너무 큰 편집, id를 받지 못한 편집)이 만든 새 서식 내용(`k:`)은 상태에도 남기지
/// 않는다. 남기면 같은 서식을 다시 쓸 때 `k:`를 보내지 않아 남이 그 서식을 찾지 못한다.
#[test]
fn a_dropped_edit_leaves_no_unsent_format() {
    for big in [true, false] {
        let (mut a, mut b) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, false));
        lease(&mut b, 20_000);
        let mut hub = Hub::new(2);
        let bold = r#"{"bold":true,"italic":true}"#;
        if big {
            lease(&mut a, 10_000);
            let mut seed = 7u32;
            let img = image::RgbImage::from_fn(700, 700, |_, _| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let b = seed.to_le_bytes();
                image::Rgb([b[1], b[2], b[3]])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            a.core.apply_char_format_native(0, 0, 0, 2, bold).unwrap();
            a.core
                .insert_picture_native(0, 0, 1, &[], &out.into_inner(), 3000, 2000, 700, 700, "png", "큰 그림", None, None)
                .unwrap();
            assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Reverted);
        } else {
            a.core.apply_char_format_native(0, 0, 0, 2, bold).unwrap();
            a.core
                .insert_picture_native(0, 0, 1, &[], &png(3), 3000, 2000, 2, 2, "png", "그림", None, None)
                .unwrap();
            assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Waiting);
            a.s.message(
                &mut a.core,
                &json!({ "type": "hwpcraft:collab-ids", "from": 0, "count": 0, "code": "exhausted", "error": "x" }),
                0.0,
            );
            lease(&mut a, 10_000);
        }
        a.s.take_notices();
        let d = state_diff(&a.s.confirmed, &a.s.st);
        assert!(d.is_empty(), "big {big}: 보내지 않은 것이 상태에 남았다 {d:?}");
        // 같은 서식을 다시 쓰면 이번에는 서식 내용도 함께 간다.
        a.core.apply_char_format_native(0, 0, 0, 2, bold).unwrap();
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
        hub.settle(&mut [&mut a, &mut b]);
        assert!(!b.s.resyncing(), "big {big}");
        assert_eq!(texts(&a.core), texts(&b.core));
    }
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
    let (bytes, meta, rev, warns) = a.s.snapshot(&a.core, false).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    assert_eq!(rev, a.s.rev());
    let mut c = peer(DocumentCore::from_bytes(&bytes).unwrap(), rev, &meta, false);
    assert!(covers(&c.s.st, &a.s.confirmed), "저장본으로 연 상태 = 확정 상태");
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
    let (bytes, _, _, _) = a.s.snapshot(&a.core, true).unwrap();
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
    let (bytes, meta, rev, _) = b.s.snapshot(&b.core, false).unwrap();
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

// ───────────────────────────── i: 세션 퍼즈 ─────────────────────────────

use craft_collab_ot::sim::Rng;

/// 퍼즈용 서버 흉내. 참가자마다 못 받은 항목을 마구 나눠 주고, 메시지는 모두 문자열 JSON을 거친다(선 형식).
struct Wire {
    log: Vec<(u64, usize, Value)>,
    seen: Vec<usize>,
    /// 알린 floor(모두가 적용한 rev, 내려가지 않는다 — doc-sync advertiseFloor).
    floor: u64,
    next_id: u64,
    /// rev마다 처음 본 확정 상태(모든 쪽이 같아야 한다).
    at: std::collections::HashMap<u64, HwpDoc>,
}

/// 호스트가 주고받는 꼴 그대로: 문자열로 바꿨다 다시 읽는다.
fn wire(m: &Value) -> Value {
    serde_json::from_str(&m.to_string()).unwrap()
}

/// doc-sync `opsClosure`와 같다: rev `from` 뒤 변경을 변환하는 데 필요한 앞쪽 변경까지 닫히는 가장 작은 시작 rev.
/// `log[i]`는 rev `i + 1`이고 그 baseRev를 든다.
fn ops_closure(log: &[(u64, usize, Value)], from: u64) -> u64 {
    let mut s = from;
    for (i, (base, ..)) in log.iter().enumerate().rev() {
        if i as u64 + 1 <= s {
            break;
        }
        s = s.min(*base);
    }
    s
}

/// 저장본으로 연 상태 `opened`가 확정 상태 `confirmed`와 같다: 서식 내용(`k:`)까지 같은 값으로 같은 것만 있다.
/// 저장본 서식표에만 있는 서식은 숨은 자료가 지운다 — 남으면 연 쪽이 그 서식을 쓸 때 서식 내용을 보내지 않는다.
fn covers(opened: &HwpDoc, confirmed: &HwpDoc) -> bool {
    let formats = |d: &HwpDoc| -> Vec<(String, Value)> {
        d.reg
            .0
            .iter()
            .filter(|(k, _)| k.starts_with(crate::collab::formats::K_PREFIX))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    same_but_formats(opened, confirmed) && formats(opened) == formats(confirmed)
}

/// 목록마다 원소 id가 한 번씩만 있다.
fn unique_ids(d: &HwpDoc) -> bool {
    d.seqs.values().all(|s| {
        let mut ids: Vec<u64> = s.0.iter().map(|e| e.0).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        ids.len() == n
    })
}

/// 개체 id가 모든 글 스토리를 통틀어 한 번만 나온다(같은 개체가 두 자리에 있으면 문서와 맞출 수 없다). 동시에 같은
/// 개체를 다시 넣으면 잠깐 겹칠 수 있고 받은 쪽이 뒤 자리를 지워 맞추므로, 다 모은 뒤에만 본다.
fn unique_objs(d: &HwpDoc) -> bool {
    let mut objs: Vec<u64> = d.text.0.values().flat_map(crate::collab::story::obj_ids).collect();
    let n = objs.len();
    objs.sort_unstable();
    objs.dedup();
    objs.len() == n
}

/// 알려진 한계 경고뿐인가(저장본에 바이트가 없는 그림 자료는 싣지 못한다).
fn known(warns: &[String]) -> bool {
    warns.iter().all(|w| w.starts_with(crate::collab::hidden::LOST_BINS))
}

fn healthy(p: &mut Peer, seed: u64, at: &str) {
    if p.s.resyncing() {
        let why: Vec<Value> = p.s.take_outbox().into_iter().filter(|m| m["type"] == "hwpcraft:collab-resync").collect();
        panic!("seed {seed} {at}: resync에 빠졌다 {why:?}");
    }
    let n = p.s.take_notices();
    assert!(n.is_empty(), "seed {seed} {at}: 안내 {n:?}");
}

impl Wire {
    /// 보낼 것을 받아 적는다(임대 청은 곧바로 들어준다, 겹치지 않는 범위로).
    fn collect(&mut self, c: usize, p: &mut Peer, read_only: bool) {
        p.s.pump(0.0);
        for m in p.s.take_outbox() {
            let m = wire(&m);
            match m["type"].as_str().unwrap() {
                "hwpcraft:collab-id-lease" => {
                    assert!(!read_only, "보기 전용이 임대를 청했다");
                    let from = self.next_id.max(m["minFrom"].as_u64().unwrap_or(0));
                    self.next_id = from + LEASE;
                    let g = json!({ "type": "hwpcraft:collab-ids", "from": from, "count": LEASE });
                    p.s.message(&mut p.core, &wire(&g), 0.0);
                }
                "hwpcraft:collab-changed" => {
                    assert!(!read_only, "보기 전용이 편집을 보냈다");
                    assert_eq!(m["kind"], "ops");
                    // 실제 서버(doc-sync)처럼 알린 floor 밑에 기댄 변경은 받지 않는다: 다른 참가자는 그 변환 재료를
                    // 이미 버렸다. 편집기는 stale을 받으면 지금 rev에서 다시 낸다.
                    let base = m["baseRev"].as_u64().unwrap();
                    if base < self.floor {
                        let r = json!({ "type": "hwpcraft:collab-reject", "seq": m["seq"], "reason": "stale" });
                        p.s.message(&mut p.core, &wire(&r), 0.0);
                        continue;
                    }
                    self.log.push((base, c, m));
                }
                t => panic!("뜻밖의 메시지 {t}"),
            }
        }
    }

    /// 못 받은 것 중 앞에서 `n`개를 한 collab-apply로 준다.
    fn deliver(&mut self, c: usize, p: &mut Peer, n: usize) {
        let from = self.seen[c];
        let to = from.saturating_add(n).min(self.log.len());
        if from == to {
            return;
        }
        let changes: Vec<Value> = self.log[from..to]
            .iter()
            .enumerate()
            .map(|(i, (base, who, m))| {
                json!({ "rev": from + i + 1, "baseRev": base, "own": *who == c, "seq": m["seq"], "data": m["data"] })
            })
            .collect();
        self.seen[c] = to;
        // 가장 늦은 쪽이 아직 받을 변경의 변환 재료까지 남긴다(그 아래만 버려도 된다).
        let slowest = self.seen.iter().copied().min().unwrap_or(0) as u64;
        self.floor = self.floor.max(ops_closure(&self.log, slowest));
        let m = json!({ "type": "hwpcraft:collab-apply", "changes": changes, "floor": self.floor });
        p.s.message(&mut p.core, &wire(&m), 0.0);
        if !p.s.resyncing() {
            assert!(unique_ids(&p.s.confirmed), "{c}번 확정 상태에 같은 id가 두 번 있다(rev {})", p.s.rev());
            let want = self.at.entry(p.s.rev()).or_insert_with(|| p.s.confirmed.clone());
            // 저장본으로 늦게 연 쪽도 서식 내용(`k:`)까지 같다(저장본 서식표에만 있는 서식은 숨은 자료가 지운다).
            let same = want.canon() == p.s.confirmed.canon();
            assert!(same, "{c}번 확정 상태가 rev {}에서 갈렸다: {:?} / {:?}", p.s.rev(), state_diff(want, &p.s.confirmed), state_diff(&p.s.confirmed, want));
        }
    }

    /// 다 보내고 다 받아 모은다. `first_late` 번부터는 저장본으로 늦게 연 사람이다.
    fn settle(&mut self, peers: &mut [Peer], ro: &[bool], seed: u64, first_late: usize) {
        for round in 0.. {
            assert!(round < 30, "seed {seed}: 모이지 않는다");
            for c in 0..peers.len() {
                self.collect(c, &mut peers[c], ro[c]);
            }
            for c in 0..peers.len() {
                self.deliver(c, &mut peers[c], usize::MAX);
                healthy(&mut peers[c], seed, &format!("settle {c}/{first_late}"));
            }
            if peers.iter().all(|p| !p.s.sc.has_pending() && !p.s.waiting())
                && self.seen.iter().all(|&s| s == self.log.len())
            {
                break;
            }
        }
        let first = peers[0].s.st.canon();
        let st0 = peers[0].s.st.clone();
        for (c, p) in peers.iter_mut().enumerate() {
            assert!(
                p.s.st.canon() == first,
                "seed {seed}: {c}번 상태가 모이지 않았다(첫 사람 → 이 사람 {:?} / 거꾸로 {:?})",
                state_diff(&st0, &p.s.st),
                state_diff(&p.s.st, &st0)
            );
            let d = state_diff(&p.s.confirmed, &p.s.st);
            assert!(d.is_empty(), "seed {seed}: 확정 상태가 문서 상태와 다르다 {d:?}");
            assert!(unique_objs(&p.s.st), "seed {seed}: {c}번 상태에 같은 개체가 두 자리에 있다");
            // 문서가 상태와 같고, 저장해 다시 열어도 같다.
            let again = capture(&mut p.s.st.clone(), &mut p.core, &mut Counter(SCRATCH_IDS)).unwrap();
            // 알려진 편차: 저장본으로 연 쪽 칸 문단은 파일에서 읽은 줄 배치를 갖고, 다른 쪽이 상태로 만든 칸은 아직
            // 짜지 않은 기본값이다. 저장할 때 키우는 표 높이(`t:<표>:obj`)를 그만큼 다르게 잴 수 있다(상태는 같다).
            let known = |op: &HwpOp| matches!(op, HwpOp::Reg(r) if r.key.starts_with("t:") && r.key.ends_with(":obj"));
            assert!(
                again.is_empty() || (c >= first_late && again.iter().all(known)),
                "seed {seed}: {c}번 문서가 상태와 다르다 {again:?}"
            );
            // 표 높이 맞춤은 멱등이다: 위 잡기가 한 번 불렀으니 더 불러도 표 높이가 그대로다(seed 120·128).
            let heights = |core: &DocumentCore| -> Vec<u32> {
                core.document
                    .sections
                    .iter()
                    .flat_map(|s| s.paragraphs.iter().flat_map(|p| p.controls.iter()))
                    .filter_map(|x| match x {
                        crate::model::control::Control::Table(t) => Some(t.common.height),
                        _ => None,
                    })
                    .collect()
            };
            let settled = heights(&p.core);
            for _ in 0..2 {
                p.core.settle_grown_table_heights();
                assert_eq!(heights(&p.core), settled, "seed {seed}: {c}번 표 높이 맞춤을 다시 부르니 높이가 바뀐다");
            }
            // 받은 변경은 바뀐 곳만 다시 짠다(tick이 문서 전체를 다시 짜지 않는다): 전체를 다시 짠 것과 같게 그린다.
            // 저장본으로 늦게 연 쪽은 파일에서 읽은 칸 줄 배치 때문에 표 높이가 다를 수 있어(알려진 편차) 뺀다.
            if c < first_late {
                let pages = |core: &DocumentCore| -> Vec<String> {
                    (0..core.page_count()).map(|i| core.render_page_svg_native(i).unwrap()).collect()
                };
                let drawn = pages(&p.core);
                p.core.rebuild_derived_state();
                assert!(drawn == pages(&p.core), "seed {seed}: {c}번 바뀐 곳만 짠 화면이 전체를 다시 짠 화면과 다르다");
            }
            if p.core.source_format == crate::parser::FileFormat::Hwpx {
                // HWPX 파일은 상태 일부(서식 값·개체 레코드 등)를 잃는다: 저장본 meta(hidden show)와 함께 열어야 상태가
                // 된다. 파일에서 연 문서라 표 높이 편차는 누구에게나 있을 수 있다.
                let (bytes, meta, _, warns) = p.s.snapshot(&p.core, true).unwrap();
                assert!(warns.iter().all(|w| w.starts_with(crate::collab::hidden::LOST_BINS)), "seed {seed}: {c}번 HWPX 저장 경고 {warns:?}");
                let mut re = DocumentCore::from_bytes(&bytes).unwrap();
                let (opened, _) = open_with(&mut re, &wire(&meta)).unwrap();
                assert!(covers(&opened, &p.s.confirmed), "seed {seed}: {c}번 HWPX 저장본+meta가 확정 상태가 아니다");
                let ops = capture(&mut opened.clone(), &mut re, &mut Counter(SCRATCH_IDS)).unwrap();
                assert!(ops.iter().all(known), "seed {seed}: {c}번 HWPX 저장본 문서가 상태와 다르다 {ops:?}");
                continue;
            }
            let mut re = DocumentCore::from_bytes(&p.core.export_hwp_native().unwrap()).unwrap();
            let ops = capture(&mut p.s.st.clone(), &mut re, &mut Counter(SCRATCH_IDS)).unwrap();
            assert!(
                ops.is_empty() || (c >= first_late && ops.iter().all(known)),
                "seed {seed}: {c}번 저장본이 상태와 다르다 {ops:?}"
            );
        }
        let t = (texts(&peers[0].core), cell_texts(&peers[0].core));
        for p in &peers[1..] {
            assert_eq!((texts(&p.core), cell_texts(&p.core)), t, "seed {seed}: 글이 다르다");
        }
    }
}

/// 2~`max`명이 명령·되돌리기·다시 하기를 섞어 하고, 서버 순서는 지키되 누가 언제 얼마나 받는지는 마구 섞는다.
/// 중간에 저장본(snapshot)으로 늦게 들어오는 사람, 보기 전용 참가자도 섞는다. 끝에 다 모은 뒤 되돌리기를 더 해 본다.
fn session_fuzz(
    seeds: std::ops::Range<u64>,
    max: usize,
    steps: usize,
    base: fn() -> DocumentCore,
    edit: fn(&mut DocumentCore, &mut Rng),
) {
    for seed in seeds {
        let mut rng = Rng::new(seed);
        let mut saves = Rng::new(seed ^ 0x5a5e_5a5e);
        let n = 2 + rng.below(max - 1);
        let mut peers: Vec<Peer> = (0..n).map(|_| peer(base(), 0, &Value::Null, false)).collect();
        // 셋 중 하나는 마지막 사람이 보기 전용.
        let mut ro = vec![false; n];
        if n > 2 && seed % 3 == 0 {
            ro[n - 1] = true;
            peers[n - 1] = peer(base(), 0, &Value::Null, true);
        }
        let mut w = Wire { log: Vec::new(), seen: vec![0; n], floor: 0, next_id: 1_000_000, at: Default::default() };
        let mut last_edit = vec![false; n];
        for step in 0..steps {
            let c = rng.below(peers.len());
            // 처음 사람 수가 max여도 늦게 들어오는 사람이 생기게 둘까지 더 받는다.
            let room = peers.len() < max + 2;
            let p = &mut peers[c];
            // 저장(request-bytes save·snapshot과 같은 길)은 따로 돌린 난수로 끼운다(아래 경로는 그대로 둔다).
            // 숨은 자료·미확정 편집·id를 기다리는 편집이 있어도 실패하지 않는다.
            if saves.chance(1, 6) {
                let (bytes, meta, _, warns) = p
                    .s
                    .snapshot(&p.core, p.core.source_format == crate::parser::FileFormat::Hwpx)
                    .unwrap_or_else(|e| panic!("seed {seed} step {step}: 저장 {e} (기다림 {})", p.s.waiting()));
                // 경고가 난 저장본(보이는 차이를 싣지 못함)으로 늦게 오면 그 사람의 상태는 확정 상태와 갈라진다(core
                // W2, 결정 대기). 갈라지는 열쇠는 경고에 적힌 것과 그 글이 쓰는 서식 내용(`k:`)뿐이어야 한다. 12-10 head
                // 퍼즈 다섯 줄 저장 2,391번 중 경고는 objects seed 13 한 장면(메모 번호 다시 매김, 미확정 중)뿐이다.
                if !known(&warns) {
                    eprintln!("seed {seed} step {step}: 저장 경고 {warns:?} (미확정 {})", p.s.st != p.s.confirmed);
                    let opened = open_with(&mut DocumentCore::from_bytes(&bytes).unwrap(), &wire(&meta)).unwrap().0;
                    let said = warns.join(" ");
                    for op in state_diff(&opened, &p.s.confirmed) {
                        let k = crate::collab::hidden::op_key(&op);
                        let fmt = k.starts_with(crate::collab::formats::K_PREFIX);
                        assert!(fmt || said.contains(k), "seed {seed} step {step}: 경고에 없는 열쇠 {k}가 갈라진다 {warns:?}");
                    }
                }
                assert!(DocumentCore::from_bytes(&bytes).is_ok());
                assert!(serde_json::to_vec(&meta).unwrap().len() <= crate::collab::hidden::META_LIMIT);
            }
            match rng.below(12) {
                0..=4 if !ro[c] => {
                    edit(&mut p.core, &mut rng);
                    // 이어 친 글처럼 앞 단계에 합치기도 한다.
                    let merge = last_edit[c] && rng.chance(1, 4);
                    p.s.edited(&mut p.core, merge, 0.0);
                    last_edit[c] = true;
                }
                5 if !ro[c] => {
                    p.s.undo(&mut p.core, false);
                    last_edit[c] = false;
                }
                6 if !ro[c] => {
                    p.s.undo(&mut p.core, true);
                    last_edit[c] = false;
                }
                7 | 8 => w.collect(c, p, ro[c]),
                9 | 10 => {
                    let k = 1 + rng.below(3);
                    w.deliver(c, p, k);
                }
                11 if room && !ro[c] => {
                    // 늦게 들어온다: 남의 확정 저장본으로 열고 그 rev부터 받는다(그쪽이 id를 기다리는 중이어도).
                    let pending = p.s.st != p.s.confirmed;
                    let (bytes, meta, rev, warns) = p
                        .s
                        .snapshot(&p.core, p.core.source_format == crate::parser::FileFormat::Hwpx)
                        .unwrap_or_else(|e| panic!("seed {seed} step {step}: 저장본 {e} (미확정 {pending})"));
                    assert!(known(&warns), "seed {seed} step {step}: 저장 경고 {warns:?}");
                    let meta = wire(&meta);
                    // 저장본 + meta(id 표·숨은 자료)로 연 상태는 확정 상태와 같다(맞춤은 그 뒤 따로 나간다).
                    let ok = covers(
                        &open_with(&mut DocumentCore::from_bytes(&bytes).unwrap(), &meta).unwrap().0,
                        &p.s.confirmed,
                    );
                    // 실제 서버(doc-sync welcome)처럼: floor는 참가자들이 적용한 rev의 최솟값이고, 늦게 온 쪽에게는
                    // opsClosure(min(저장본 rev, floor)) 뒤 변경을 모두 준다. 브리지는 첫 변경이 저장본 rev 이하이면
                    // floor를 그 앞으로 낮춰 넘긴다(collab-client startFloor). 저장본 rev 이하 변경은 변환 재료다.
                    let floor = w.seen.iter().copied().min().unwrap_or(0) as u64;
                    let from = ops_closure(&w.log, rev.min(floor));
                    let start_floor = if from < rev { floor.min(from) } else { floor };
                    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
                    let mut s = Session::start(&mut core, rev, Some(start_floor), &meta, false).unwrap();
                    let warns = s.take_warns();
                    assert!(known(&warns), "seed {seed} step {step}: 열기 경고 {warns:?}");
                    let late = Peer { core, s };
                    assert!(
                        ok,
                        "seed {seed} step {step}: 저장본으로 연 상태 ≠ 확정 상태"
                    );
                    peers.push(late);
                    ro.push(false);
                    last_edit.push(false);
                    w.seen.push(from as usize);
                    continue;
                }
                _ => {}
            }
            healthy(&mut peers[c], seed, &format!("step {step}"));
        }
        w.settle(&mut peers, &ro, seed, n);
        // 다 모은 뒤에도 각자 되돌리기·다시 하기를 몇 번 하고 다시 모은다.
        for _ in 0..2 {
            for c in 0..peers.len() {
                if ro[c] {
                    continue;
                }
                for _ in 0..1 + rng.below(4) {
                    let redo = rng.chance(1, 4);
                    let p = &mut peers[c];
                    p.s.undo(&mut p.core, redo);
                }
                healthy(&mut peers[c], seed, "끝 되돌리기");
            }
            w.settle(&mut peers, &ro, seed, n);
        }
    }
}

#[test]
fn session_fuzz_text_and_formats() {
    session_fuzz(0..40, 4, 80, crate::collab::engine::tests::base, crate::collab::engine::tests::random_edit);
}

#[test]
fn session_fuzz_tables() {
    session_fuzz(0..30, 4, 80, crate::collab::table::tests::table_doc, crate::collab::table::tests::random_table_edit);
}

/// 칸 합치기·행 지우기, 메모 넣기·고치기·지우기, 그림 넣기·지우기에 되돌리기·늦은 참여·저장을 섞는다.
/// 메모 필드에는 만든 시각이 들어가므로, 참가자마다 같은 문서가 되게 시각을 0으로 둔다.
fn mixed_doc() -> DocumentCore {
    use crate::model::control::{Control, FieldType};
    let mut core = crate::collab::table::tests::table_doc();
    core.insert_memo_json_native(0, 0, 0, 2, r#"{"author":"가","text":"메모 하나"}"#).unwrap();
    core.insert_picture_native(0, 0, 1, &[], &png(7), 2000, 1500, 2, 2, "png", "", None, None).unwrap();
    for c in core.document.sections[0].paragraphs.iter_mut().flat_map(|p| p.controls.iter_mut()) {
        if let Control::Field(f) = c {
            if f.field_type == FieldType::Memo {
                let mut parts: Vec<String> = f.command.split('/').map(str::to_string).collect();
                parts[3] = "0".into();
                parts[4] = "0".into();
                f.command = parts.join("/");
            }
        }
    }
    core
}

fn mixed_edit(core: &mut DocumentCore, rng: &mut Rng) {
    use crate::model::control::{Control, FieldType};
    let memos: Vec<u32> = core.document.sections[0]
        .paragraphs
        .iter()
        .flat_map(|p| &p.controls)
        .filter_map(|c| match c {
            Control::Field(f) if f.field_type == FieldType::Memo => Some(f.field_id),
            _ => None,
        })
        .collect();
    let pics: Vec<(usize, usize)> = core.document.sections[0]
        .paragraphs
        .iter()
        .enumerate()
        .flat_map(|(pi, p)| {
            p.controls.iter().enumerate().filter(|(_, c)| matches!(c, Control::Picture(_))).map(move |(ci, _)| (pi, ci))
        })
        .collect();
    let len = core.document.sections[0].paragraphs[0].text.chars().count();
    let _ = match rng.below(11) {
        0..=4 => {
            crate::collab::table::tests::random_table_edit(core, rng);
            return;
        }
        // 칸 글에 새 글자 모양(지운 행·덮인 칸에만 남는 서식이 생긴다).
        10 => {
            let (pi, ci) = crate::collab::table::tests::find_table(core);
            let Control::Table(t) = &core.document.sections[0].paragraphs[pi].controls[ci] else { unreachable!() };
            let cell = rng.below(t.cells.len());
            let n = t.cells[cell].paragraphs[0].text.chars().count();
            if n == 0 {
                return;
            }
            let look = crate::collab::engine::tests::CHAR_LOOKS[rng.below(crate::collab::engine::tests::CHAR_LOOKS.len())];
            core.apply_char_format_in_cell_native(0, pi, ci, cell, 0, 0, n, look).map_err(|e| format!("{e:?}"))
        }
        5 if len > 1 => core
            .insert_memo_json_native(0, 0, rng.below(len - 1), 1, r#"{"author":"나","text":"새 메모"}"#)
            .map_err(|e| format!("{e:?}"))
            .map(|_| String::new()),
        6 if !memos.is_empty() => core
            .remove_memo(memos[rng.below(memos.len())])
            .map_err(|e| format!("{e:?}")),
        7 if !memos.is_empty() => core
            .set_memo_text(memos[rng.below(memos.len())], ["고친 메모", "가\n나"][rng.below(2)])
            .map_err(|e| format!("{e:?}")),
        8 if !pics.is_empty() => {
            let (pi, ci) = pics[rng.below(pics.len())];
            core.delete_control_native(0, pi, ci).map_err(|e| format!("{e:?}"))
        }
        9 => core
            .insert_picture_native(0, 0, 0, &[], &png(rng.below(3) as u8 + 8), 2000, 1500, 2, 2, "png", "", None, None)
            .map(|_| String::new())
            .map_err(|e| format!("{e:?}")),
        _ => Ok(String::new()),
    };
}

#[test]
fn session_fuzz_mixed_with_saves() {
    // 83: 저장본 서식표에만 있는 서식(`k:`)을 숨은 자료가 지우고, show를 반영한 뒤 다시 잡을 때 그 `k:`는 보지 않는다.
    // 114: 보기 전용이 혼자 잡은 맞춤을 편집하는 쪽이 보낸 같은 맞춤과 겹쳐 넣지 않는다.
    // 120·128: 파일로 연 참가자의 표 높이 맞춤이 편집 이력(로드 때 행 배분)에 기대 부를 때마다 자라지 않는다.
    for seed in (0..30).chain([83, 114, 120, 128]) {
        session_fuzz(seed..seed + 1, 4, 90, mixed_doc, mixed_edit);
    }
}

/// HWPX로 연 혼합 문서(저장본도 HWPX). 저장본이 잃는 보이는 값은 hidden `show`로 늦게 온 쪽에 간다.
fn mixed_hwpx_doc() -> DocumentCore {
    DocumentCore::from_bytes(&mixed_doc().export_hwpx_native().unwrap()).unwrap()
}

#[test]
fn session_fuzz_hwpx_with_saves() {
    for seed in 0..30 {
        session_fuzz(seed..seed + 1, 4, 90, mixed_hwpx_doc, mixed_edit);
    }
}

#[test]
fn session_fuzz_objects() {
    session_fuzz(0..30, 4, 70, crate::collab::object::tests::object_doc, crate::collab::object::tests::object_edit);
}


// ───── i: 정해 둔 충돌(내가 고친 칸·개체를 남이 지우고, 나는 되돌린다 등) ─────

fn group(n: usize, base: fn() -> DocumentCore) -> (Wire, Vec<Peer>) {
    let peers = (0..n).map(|_| peer(base(), 0, &Value::Null, false)).collect();
    (Wire { log: Vec::new(), seen: vec![0; n], floor: 0, next_id: 1_000_000, at: Default::default() }, peers)
}

/// 다 주고받아 모으고 검사한다(`first_late`번부터 늦게 연 사람).
fn sync(w: &mut Wire, peers: &mut [Peer], first_late: usize) {
    let ro = vec![false; peers.len()];
    w.settle(peers, &ro, 0, first_late);
}

/// 편집을 상태에 잡고 바로 보낼 묶음에 넣는다(아직 아무도 받지 않음).
fn act(w: &mut Wire, c: usize, p: &mut Peer, f: impl FnOnce(&mut DocumentCore)) {
    f(&mut p.core);
    p.s.edited(&mut p.core, false, 0.0);
    healthy(p, 0, "편집");
    w.collect(c, p, false);
}

fn undo_now(w: &mut Wire, c: usize, p: &mut Peer, redo: bool) {
    assert!(p.s.undo(&mut p.core, redo), "{c}번: 되돌릴 것이 없다");
    healthy(p, 0, "되돌리기");
    w.collect(c, p, false);
}

/// 시험이 낮춘 thread_local 상한. 스코프를 벗어나면(중간 단언이 실패해도) 옛 값으로 되돌린다.
struct Lowered(&'static std::thread::LocalKey<std::cell::Cell<usize>>, usize);

impl Drop for Lowered {
    fn drop(&mut self) {
        self.0.with(|c| c.set(self.1));
    }
}

fn lower(cap: &'static std::thread::LocalKey<std::cell::Cell<usize>>, to: usize) -> Lowered {
    Lowered(cap, cap.with(|c| c.replace(to)))
}

fn table_of(core: &DocumentCore) -> (usize, usize, u16, u16) {
    let (pi, ci) = crate::collab::table::tests::find_table(core);
    let crate::model::control::Control::Table(t) = &core.document.sections[0].paragraphs[pi].controls[ci] else {
        unreachable!()
    };
    (pi, ci, t.row_count, t.col_count)
}

/// 한 편집이 상한보다 많은 칸을 늘려도(65,537칸 같은) 보내는 쪽이 상한 아래 묶음으로 나눠 보내므로 받는 쪽은
/// resync하지 않는다. 되돌리기도 같다. 시험은 상한을 4칸으로 낮추고 행 셋(9칸)을 한 편집으로 넣는다.
#[test]
fn a_big_growth_is_sent_in_bundles_under_the_cap() {
    let cap = lower(&crate::collab::table::GROW_CAP, 4);
    let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
    let (pi, ci, nr, _) = table_of(&peers[0].core);
    act(&mut w, 0, &mut peers[0], |d| {
        for _ in 0..3 {
            d.insert_table_row_native(0, pi, ci, 0, true).unwrap();
        }
    });
    sync(&mut w, &mut peers, 2);
    assert!(!peers[1].s.resyncing(), "받는 쪽이 resync하지 않는다");
    assert_eq!(table_of(&peers[1].core).2, nr + 3);
    // 행 셋을 지웠다가 되돌리면 9칸이 다시 는다.
    act(&mut w, 1, &mut peers[1], |d| {
        for _ in 0..3 {
            d.delete_table_row_native(0, pi, ci, 0).unwrap();
        }
    });
    sync(&mut w, &mut peers, 2);
    undo_now(&mut w, 1, &mut peers[1], false);
    sync(&mut w, &mut peers, 2);
    drop(cap);
    assert!(!peers[0].s.resyncing(), "되돌리기를 받은 쪽도 resync하지 않는다");
    assert_eq!(table_of(&peers[0].core).2, nr + 3);
    assert_eq!(cell_texts(&peers[0].core), cell_texts(&peers[1].core));
}

/// 한 번에 키우는 칸 수 상한은 받은 자료에만 건다: 내 미확정 행 지우기를 되돌려 저장본을 만들거나, 내 행 지우기를
/// 되돌리는 것은 상한보다 많은 칸을 다시 넣어도 된다(sec S3).
#[test]
fn my_own_row_delete_is_not_held_to_the_growth_cap() {
    let cap = lower(&crate::collab::table::GROW_CAP, 2);
    let (mut w, mut peers) = group(1, crate::collab::table::tests::table_doc);
    let (pi, ci, ..) = table_of(&peers[0].core);
    act(&mut w, 0, &mut peers[0], |c| {
        c.delete_table_row_native(0, pi, ci, 1).unwrap();
    });
    assert!(peers[0].s.sc.has_pending(), "행 지우기를 쥐었다");
    let saved = peers[0].s.snapshot(&peers[0].core, false);
    undo_now(&mut w, 0, &mut peers[0], false);
    drop(cap);
    saved.expect("미확정 행 지우기가 있어도 저장한다");
    assert_eq!(table_of(&peers[0].core).2, 2, "되돌리면 행이 돌아온다");
}

#[test]
fn my_cell_edit_vs_their_row_delete_then_my_undo() {
    for mine_first in [true, false] {
        let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
        let (pi, ci, ..) = table_of(&peers[0].core);
        let (a, b) = peers.split_at_mut(1);
        let type_in = |c: &mut DocumentCore| {
            // 2행 3열: 칸 3은 둘째 행 첫 칸.
            c.insert_text_in_cell_native(0, pi, ci, 3, 0, 0, "내 글").unwrap();
        };
        let del_row = |c: &mut DocumentCore| {
            c.delete_table_row_native(0, pi, ci, 1).unwrap();
        };
        if mine_first {
            act(&mut w, 0, &mut a[0], type_in);
            act(&mut w, 1, &mut b[0], del_row);
        } else {
            act(&mut w, 1, &mut b[0], del_row);
            act(&mut w, 0, &mut a[0], type_in);
        }
        sync(&mut w, &mut peers, 2);
        assert_eq!(table_of(&peers[0].core).2, 1, "지운 행은 지워진 채다");
        // 내 되돌리기는 지워진 행을 살리지 않는다(내 것이 아님) — 문제없이 지나가야 한다.
        undo_now(&mut w, 0, &mut peers[0], false);
        sync(&mut w, &mut peers, 2);
        // 지운 쪽이 되돌리면 행이 한 번만 돌아온다. 내 글은 되돌렸으니 없다.
        undo_now(&mut w, 1, &mut peers[1], false);
        sync(&mut w, &mut peers, 2);
        assert_eq!(table_of(&peers[0].core).2, 2, "행이 한 번 돌아온다");
        assert!(!cell_texts(&peers[0].core).concat().contains("내 글"), "{:?}", cell_texts(&peers[0].core));
        // 다시 하기도 모인다.
        undo_now(&mut w, 0, &mut peers[0], true);
        sync(&mut w, &mut peers, 2);
    }
}

/// 내가 넣은 그림을 남이 지우고, 나는 넣기를 되돌리고(흡수됨), 남은 지우기를 되돌린다: 그림이 값과 함께
/// 돌아온다. 전에는 내 되돌림이 개체 값(`o:`)·그림 자료(`bin:`)까지 지워 "개체 N의 값이 상태에 없다"로 resync했다
/// (혼합 퍼즈 seed 8·13·22).
#[test]
fn their_undo_brings_back_a_picture_i_undid() {
    for together in [false, true] {
        let (mut w, mut peers) = group(2, doc);
        act(&mut w, 0, &mut peers[0], |d| {
            d.insert_picture_native(0, 0, 0, &[], &png(7), 2000, 1500, 2, 2, "png", "", None, None).unwrap();
        });
        sync(&mut w, &mut peers, 2);
        assert_eq!(pictures(&peers[1].core), 1);
        let (pi, ci) = peers[1].core.document.sections[0]
            .paragraphs
            .iter()
            .enumerate()
            .find_map(|(pi, p)| {
                p.controls
                    .iter()
                    .position(|c| matches!(c, crate::model::control::Control::Picture(_)))
                    .map(|ci| (pi, ci))
            })
            .unwrap();
        act(&mut w, 1, &mut peers[1], |d| {
            d.delete_control_native(0, pi, ci).unwrap();
        });
        if together {
            // 지우기를 받기 전에 되돌린다: 둘이 같은 그림을 함께 지운 꼴.
            undo_now(&mut w, 0, &mut peers[0], false);
            sync(&mut w, &mut peers, 2);
        } else {
            sync(&mut w, &mut peers, 2);
            // 내 넣기는 남의 지우기에 다 흡수됐다: 되돌릴 것이 없다(빈 단계는 건너뛴다).
            let a = &mut peers[0];
            assert!(!a.s.undo(&mut a.core, false));
            healthy(&mut peers[0], 0, "흡수된 되돌리기");
            w.collect(0, &mut peers[0], false);
        }
        undo_now(&mut w, 1, &mut peers[1], false);
        sync(&mut w, &mut peers, 2);
        assert_eq!(pictures(&peers[0].core), 1, "together {together}");
        assert_eq!(pictures(&peers[1].core), 1, "together {together}");
    }
}

#[test]
fn my_object_edit_vs_their_delete_then_my_undo() {
    let (mut w, mut peers) = group(3, crate::collab::object::tests::object_doc);
    // 글상자: 본문 둘째 문단의 글상자 도형.
    let (pi, ci) = {
        let paras = &peers[0].core.document.sections[0].paragraphs;
        paras
            .iter()
            .enumerate()
            .find_map(|(pi, p)| {
                p.controls.iter().position(|c| match c {
                    crate::model::control::Control::Shape(s) => s.drawing().is_some_and(|d| d.text_box.is_some()),
                    _ => false,
                })
                .map(|ci| (pi, ci))
            })
            .expect("글상자")
    };
    let pic = peers[0].core.document.sections[0].paragraphs[pi]
        .controls
        .iter()
        .position(|c| matches!(c, crate::model::control::Control::Picture(_)))
        .expect("그림");
    let (a, rest) = peers.split_at_mut(1);
    let (b, c) = rest.split_at_mut(1);
    act(&mut w, 0, &mut a[0], |d| {
        d.insert_text_in_cell_by_path(0, pi, &[(ci, 0, 0)], 0, "내 글").unwrap();
    });
    act(&mut w, 2, &mut c[0], |d| {
        d.set_picture_properties_native(0, pi, pic, r#"{"width":5000}"#).unwrap();
    });
    // 글상자를 지운다(그림보다 뒤라 그림 자리는 그대로).
    act(&mut w, 1, &mut b[0], |d| {
        d.delete_control_native(0, pi, ci).unwrap();
    });
    act(&mut w, 1, &mut b[0], |d| {
        d.delete_control_native(0, pi, pic).unwrap();
    });
    sync(&mut w, &mut peers, 3);
    undo_now(&mut w, 0, &mut peers[0], false);
    undo_now(&mut w, 2, &mut peers[2], false);
    sync(&mut w, &mut peers, 3);
    // 지운 쪽이 다 되돌리면 개체가 하나씩 돌아온다.
    undo_now(&mut w, 1, &mut peers[1], false);
    undo_now(&mut w, 1, &mut peers[1], false);
    sync(&mut w, &mut peers, 3);
    assert_eq!(pictures(&peers[0].core), pictures(&crate::collab::object::tests::object_doc()));
}

#[test]
fn two_delete_the_same_row_and_both_undo() {
    for apart in [true, false] {
        let (mut w, mut peers) = group(3, crate::collab::table::tests::table_doc);
        let (pi, ci, ..) = table_of(&peers[0].core);
        for c in 0..2 {
            act(&mut w, c, &mut peers[c], |d| {
                d.delete_table_row_native(0, pi, ci, 1).unwrap();
            });
        }
        act(&mut w, 2, &mut peers[2], |d| {
            d.insert_text_in_cell_native(0, pi, ci, 0, 0, 0, "셋째").unwrap();
        });
        sync(&mut w, &mut peers, 3);
        assert_eq!(table_of(&peers[0].core).2, 1);
        // apart: 한쪽 되돌리기를 다 받은 뒤 다른 쪽이 되돌린다. 아니면 둘이 동시에 되돌린다.
        undo_now(&mut w, 0, &mut peers[0], false);
        if apart {
            sync(&mut w, &mut peers, 3);
        }
        undo_now(&mut w, 1, &mut peers[1], false);
        sync(&mut w, &mut peers, 3);
        assert_eq!(table_of(&peers[0].core).2, 2, "apart {apart}: 행이 한 번만 돌아온다");
    }
}

fn memo_ids(core: &DocumentCore) -> Vec<u32> {
    use crate::model::control::{Control, FieldType};
    core.document.sections[0]
        .paragraphs
        .iter()
        .flat_map(|p| &p.controls)
        .filter_map(|c| match c {
            Control::Field(f) if f.field_type == FieldType::Memo => Some(f.field_id),
            _ => None,
        })
        .collect()
}

/// 둘이 동시에 메모를 넣으면 같은 번호를 받는다. 받은 쪽이 뒤 메모 번호를 고쳐 보내기 전(미확정)에 저장하면 확정 상태는
/// 번호가 겹친 채다. 그 저장본으로 늦게 들어온 쪽도 모두가 모인 뒤에는 같은 상태여야 한다(core W2, 퍼즈 objects seed 13).
#[test]
fn a_save_while_a_memo_number_fix_is_pending_still_converges_for_a_late_joiner() {
    let (mut w, mut peers) = group(2, doc);
    act(&mut w, 0, &mut peers[0], |d| {
        d.insert_memo_json_native(0, 0, 0, 2, r#"{"author":"가","text":"첫 메모"}"#).unwrap();
    });
    act(&mut w, 1, &mut peers[1], |d| {
        d.insert_memo_json_native(0, 1, 0, 2, r#"{"author":"나","text":"둘째 메모"}"#).unwrap();
    });
    // 둘 다 서버에 들어가고 1번만 모두 받는다: 1번은 번호 고침을 잡아 쥔다(아직 보내지 않음).
    for c in 0..2 {
        w.collect(c, &mut peers[c], false);
    }
    w.deliver(1, &mut peers[1], usize::MAX);
    assert!(peers[1].s.sc.has_pending(), "번호 고침을 쥐었다");
    let (bytes, meta, rev, warns) = peers[1].s.snapshot(&peers[1].core, false).unwrap();
    eprintln!("저장 경고: {warns:?}");
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let key = warns
        .iter()
        .find_map(|w| w.split("o:").nth(1))
        .map(|n| format!("o:{}", n.trim_end_matches(|c: char| !c.is_ascii_digit())))
        .expect("겹친 메모 번호가 경고에 나온다");
    let s = Session::start(&mut core, rev, Some(0), &wire(&meta), false).unwrap();
    // 막 연 쪽은 그 열쇠에서 확정 상태와 잠깐 다르다(저장본 문서가 겹친 번호를 고쳐 담았다).
    assert_ne!(s.st.reg.0.get(&key), peers[1].s.confirmed.reg.0.get(&key), "{key}");
    peers.push(Peer { core, s });
    w.seen.push(rev as usize);
    // 쥔 번호 고침이 확정되면 모두 같은 번호로 모인다(sync가 상태·문서를 모두 견준다).
    sync(&mut w, &mut peers, 2);
    assert_eq!(peers[2].s.st.reg.0.get(&key), peers[0].s.st.reg.0.get(&key), "{key}");
}

/// 둘이 같은 메모를 지우고 둘 다 되돌린다: 메모는 한 번만 돌아온다. apart면 한쪽 되돌리기를 받은 뒤 되돌린다(내
/// 되돌림이 이미 있는 개체를 다시 넣지 않는다). 아니면 동시에 되돌려 확정 상태에 한 개체가 두 자리에 생기고, 받은
/// 쪽이 뒤 자리를 지워 맞춘다. 그동안 메모 글을 고친 것도 함께 모인다(혼합 퍼즈 seed 0·1·27).
#[test]
fn two_delete_the_same_memo_and_both_undo() {
    for apart in [true, false] {
        let (mut w, mut peers) = group(3, mixed_doc);
        let id = memo_ids(&peers[0].core)[0];
        for c in 0..2 {
            act(&mut w, c, &mut peers[c], |d| {
                d.remove_memo(id).unwrap();
            });
        }
        sync(&mut w, &mut peers, 3);
        assert!(memo_ids(&peers[0].core).is_empty());
        undo_now(&mut w, 0, &mut peers[0], false);
        if apart {
            sync(&mut w, &mut peers, 3);
        }
        undo_now(&mut w, 1, &mut peers[1], false);
        // 겹친 것을 받기 전에 0번이 메모 글을 두 번 고친다.
        for text in ["고친 메모", "가\n나"] {
            let id = memo_ids(&peers[0].core)[0];
            act(&mut w, 0, &mut peers[0], |d| {
                d.set_memo_text(id, text).unwrap();
            });
        }
        sync(&mut w, &mut peers, 3);
        for (c, p) in peers.iter().enumerate() {
            assert_eq!(memo_ids(&p.core).len(), 1, "apart {apart}: {c}번 메모가 한 번만 돌아온다");
        }
    }
}

/// 다시 열기(reset)는 새 저장본에서 시작한다: 전에 상태에만 둔 보기 전용 맞춤 표시는 지운다(core S2).
#[test]
fn a_reset_forgets_the_view_only_fix() {
    let mut core = mixed_doc();
    let bytes = core.export_hwp_native().unwrap();
    let mut s = Session::start(&mut core, 0, Some(0), &Value::Null, true).unwrap();
    s.view_fix = true;
    let mut again = DocumentCore::from_bytes(&bytes).unwrap();
    s.reset(&mut again, 0, Some(0), &Value::Null).unwrap();
    assert!(!s.view_fix);
}

/// 겹친 개체 고침을 보내 두고 아직 확정되지 않았는데 다시 고침을 정하면, 미확정 고침 위로 옮긴 op는 아무것도
/// 하지 않는다: 빈 변경을 보내지 않는다(core S4).
#[test]
fn a_dup_fix_already_sent_is_not_sent_again() {
    let mut core = mixed_doc();
    let mut s = Session::start(&mut core, 0, Some(0), &Value::Null, false).unwrap();
    let body = first_body(&s.st);
    let has_memo = |v: &Value| {
        v["o"].as_u64().is_some_and(|id| s.st.text.0.contains_key(&crate::collab::object::inner_key(id, "memo")))
    };
    let embed = s
        .st
        .story(&body)
        .ops()
        .iter()
        .find_map(|op| match op {
            DOp::Insert { ins: Insert::Embed(v), .. } if has_memo(v) => Some(v.clone()),
            _ => None,
        })
        .expect("메모 embed");
    let dup = text_op(&body, Delta::new().insert_embed(embed, None));
    apply_remote(&mut s.st, &mut core, std::slice::from_ref(&dup)).unwrap();
    s.confirmed.apply(&dup).unwrap();
    assert!(s.drop_dup_objs(&mut core).unwrap(), "처음에는 고친다");
    let sent = s.sc.pending().len();
    assert!(!s.drop_dup_objs(&mut core).unwrap(), "이미 보낸 고침은 다시 내지 않는다");
    assert_eq!(s.sc.pending().len(), sent);
}

#[test]
fn a_late_joiner_with_hidden_state_follows_merge_split_and_row_undo() {
    let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
    let (pi, ci, ..) = table_of(&peers[0].core);
    // 합쳐서 덮인 칸 글, 지운 행의 칸은 문서에 없고 상태에만 남는다(숨은 자료).
    act(&mut w, 0, &mut peers[0], |d| {
        d.merge_table_cells_native(0, pi, ci, 0, 0, 0, 1).unwrap();
    });
    act(&mut w, 1, &mut peers[1], |d| {
        d.delete_table_row_native(0, pi, ci, 1).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    let (bytes, meta, rev, warns) = peers[0].s.snapshot(&peers[0].core, false).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    let meta = wire(&meta);
    assert!(meta.get("hidden").is_some(), "숨은 자료가 실린다: {meta}");
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
    let mut late = Peer { core, s };
    assert!(covers(&late.s.st, &peers[0].s.confirmed), "연 상태 = 확정 상태");
    let left = capture(&mut late.s.st.clone(), &mut late.core, &mut Counter(SCRATCH_IDS)).unwrap();
    assert!(left.is_empty(), "연 문서 = 연 상태 {left:?}");
    peers.push(late);
    w.seen.push(0);
    sync(&mut w, &mut peers, 2);
    // 늦게 온 쪽이 나누고, 지운 쪽이 행을 되돌린다: 숨어 있던 칸이 다시 나타난다.
    act(&mut w, 2, &mut peers[2], |d| {
        d.split_table_cell_native(0, pi, ci, 0, 0).unwrap();
    });
    undo_now(&mut w, 1, &mut peers[1], false);
    sync(&mut w, &mut peers, 2);
    assert_eq!(table_of(&peers[2].core).2, 2);
    assert!(cell_texts(&peers[2].core).concat().contains("칸4"), "{:?}", cell_texts(&peers[2].core));
}

/// 받은 묶음의 칸 수 상한(`MAX_GROW_CELLS`)은 저장본 숨은 자료에 걸지 않는다: 상한보다 큰 표를 지운 저장본으로
/// 늦게 온 쪽도 숨은 자료를 버리지 않고, 지운 쪽의 되돌리기를 받는다. 시험은 상한을 4칸으로 낮추고 6칸 표를 지운다.
#[test]
fn a_saved_copy_hiding_a_table_over_the_growth_cap_keeps_its_hidden_state() {
    let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
    let (pi, ci, nr, _) = table_of(&peers[0].core);
    let before = cell_texts(&peers[0].core);
    act(&mut w, 1, &mut peers[1], |d| {
        d.delete_table_control_native(0, pi, ci).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    let cap = lower(&crate::collab::table::GROW_CAP, 4);
    let (bytes, meta, rev, warns) = peers[0].s.snapshot(&peers[0].core, false).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    let meta = wire(&meta);
    assert!(meta.get("hidden").is_some(), "지운 표가 숨은 자료로 실린다: {meta}");
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let mut s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
    let warns = s.take_warns();
    drop(cap);
    assert!(warns.is_empty(), "숨은 자료를 버리지 않는다: {warns:?}");
    assert!(covers(&s.st, &peers[0].s.confirmed), "연 상태 = 확정 상태");
    peers.push(Peer { core, s });
    w.seen.push(0);
    sync(&mut w, &mut peers, 2);
    undo_now(&mut w, 1, &mut peers[1], false);
    sync(&mut w, &mut peers, 2);
    assert!(!peers[2].s.resyncing(), "늦게 온 쪽이 되돌리기를 받는다");
    assert_eq!(table_of(&peers[2].core).2, nr);
    assert_eq!(cell_texts(&peers[2].core), before);
}

/// 동시 행·열 넣기가 만난 칸은 속성 열쇠 없이 기본값으로 그려진다. 저장본을 다시 열면 같은 값이 열쇠로 생기니,
/// 저장본은 그 열쇠를 지우는 op를 실어 늦게 온 사람의 상태를 남과 똑같이 맞춘다(경고 없이).
#[test]
fn a_late_joiner_matches_a_cell_made_by_concurrent_row_and_column_inserts() {
    let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
    let (pi, ci, nr, nc) = table_of(&peers[0].core);
    act(&mut w, 0, &mut peers[0], |d| {
        d.insert_table_row_native(0, pi, ci, 0, true).unwrap();
    });
    act(&mut w, 1, &mut peers[1], |d| {
        d.insert_table_column_native(0, pi, ci, 0, true).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    assert_eq!(table_of(&peers[0].core).2..=table_of(&peers[0].core).3, nr + 1..=nc + 1);
    let (bytes, meta, rev, warns) = peers[0].s.snapshot(&peers[0].core, false).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    let meta = wire(&meta);
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
    assert!(
        s.st.canon() == peers[0].s.confirmed.canon(),
        "연 상태 = 확정 상태: {:?}",
        state_diff(&s.st, &peers[0].s.confirmed)
    );
    let mut late = Peer { core, s };
    let left = capture(&mut late.s.st.clone(), &mut late.core, &mut Counter(SCRATCH_IDS)).unwrap();
    assert!(left.is_empty(), "연 문서 = 연 상태 {left:?}");
    peers.push(late);
    w.seen.push(0);
    sync(&mut w, &mut peers, 2);
}

/// 한 번의 잡기 안에서 새 글자 모양을 만들고 그 글을 지우면 모양은 서식표에만 남는다. 잡기가 그 `k:`도 보내야
/// 저장본으로 늦게 들어온 사람(서식표 항목을 모두 싣는다)의 상태가 남과 같다.
#[test]
fn an_unused_new_format_still_reaches_everyone() {
    let (mut w, mut peers) = group(2, doc);
    act(&mut w, 0, &mut peers[0], |d| {
        d.insert_text_native(0, 0, 0, "새글").unwrap();
        d.apply_char_format_native(0, 0, 0, 2, r#"{"bold":true,"italic":true}"#).unwrap();
        d.delete_text_native(0, 0, 0, 2).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    let (bytes, meta, rev, warns) = peers[0].s.snapshot(&peers[0].core, false).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    let meta = wire(&meta);
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
    assert!(
        s.st.canon() == peers[1].s.st.canon(),
        "늦게 온 사람 = 받기만 한 사람: {:?}",
        state_diff(&peers[1].s.st, &s.st)
    );
    peers.push(Peer { core, s });
    w.seen.push(0);
    sync(&mut w, &mut peers, 2);
}

// ───── 저장본 숨은 자료(meta hidden) ─────

/// 합친 칸·지운 행이 남긴 숨은 자료가 있는 저장본과, 그 meta에서 hidden만 뺀 meta로 연 상태.
fn hidden_fixture() -> (Vec<u8>, Value, u64, HwpDoc) {
    let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
    let (pi, ci, ..) = table_of(&peers[0].core);
    act(&mut w, 0, &mut peers[0], |d| {
        d.merge_table_cells_native(0, pi, ci, 0, 0, 0, 1).unwrap();
    });
    act(&mut w, 1, &mut peers[1], |d| {
        d.delete_table_row_native(0, pi, ci, 1).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    let (bytes, meta, rev, _) = peers[0].s.snapshot(&peers[0].core, false).unwrap();
    let meta = wire(&meta);
    assert!(meta.get("hidden").is_some());
    let mut plain = meta.clone();
    plain.as_object_mut().unwrap().remove("hidden");
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let base = Session::start(&mut core, rev, Some(0), &plain, false).unwrap().st;
    (bytes, meta, rev, base)
}

/// 보기 전용은 받은 변경 뒤 맞춤(빈 칸에 문단 하나 등)을 상태에만 반영하고 보내지 않는다. 편집하는 쪽이 같은 맞춤을
/// 보내오면 그것을 두 번 넣지 않고 확정 상태와 같아야 한다(혼합 퍼즈 seed 114).
#[test]
fn a_viewer_does_not_double_a_fix_that_an_editor_sends() {
    let (mut w, mut peers) = group(2, mixed_doc);
    peers.push(peer(mixed_doc(), 0, &Value::Null, true));
    w.seen.push(0);
    // 칸 글을 통째로 지우는 변경(문서는 칸에 문단 하나를 남기므로 받은 쪽마다 맞춤이 생긴다).
    let st = &peers[0].s.st;
    let cell = st.text.0.keys().find(|k| k.starts_with("c:")).unwrap().clone();
    let mut d = Delta::new();
    d.push(DOp::Delete(st.story(&cell).target_len()));
    let wipe = json!({ "seq": 1, "data": { "ops": wire_out(&[text_op(&cell, d)]) } });
    w.log.push((0, 99, wipe));
    // 보기 전용이 먼저 받아 맞춤을 혼자 잡는다. 그 뒤 편집하는 쪽이 같은 맞춤을 보낸다.
    w.deliver(2, &mut peers[2], 1);
    healthy(&mut peers[2], 0, "보기 전용 받기");
    w.deliver(1, &mut peers[1], usize::MAX);
    w.collect(1, &mut peers[1], false);
    assert_eq!(w.log.len(), 2, "편집하는 쪽이 맞춤을 보낸다");
    sync(&mut w, &mut peers, 3);
    assert_eq!(peers[2].s.st.canon(), peers[2].s.confirmed.canon(), "보기 전용 상태 = 확정 상태");
}

/// 보기 전용 쪽 저장본으로 늦게 온 쪽도 확정 상태에서 시작한다(결정 31). 혼자 잡은 맞춤(view_fix)은 미확정 편집이
/// 아니라 되돌리지 않고 저장한다. 문서가 확정 상태를 그대로 담지 못하는 맞춤(빈 칸의 문단 하나)이라서, 확정 상태와의
/// 차이는 `id_table`이 숨은 자료로 싣는다.
#[test]
fn a_viewer_snapshot_leaves_out_its_own_fix() {
    for hwpx in [false, true] {
        let (mut w, mut peers) = group(2, mixed_doc);
        peers.push(peer(mixed_doc(), 0, &Value::Null, true));
        w.seen.push(0);
        let st = &peers[0].s.st;
        let cell = st.text.0.keys().find(|k| k.starts_with("c:")).unwrap().clone();
        let mut d = Delta::new();
        d.push(DOp::Delete(st.story(&cell).target_len()));
        let wipe = json!({ "seq": 1, "data": { "ops": wire_out(&[text_op(&cell, d)]) } });
        w.log.push((0, 99, wipe));
        w.deliver(2, &mut peers[2], 1);
        let v = &peers[2];
        assert!(v.s.view_fix, "보기 전용이 맞춤을 혼자 잡았다");
        assert_ne!(v.s.st.canon(), v.s.confirmed.canon());
        let (bytes, meta, rev, warns) = v.s.snapshot(&v.core, hwpx).unwrap();
        assert!(known(&warns), "{warns:?}");
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let late = Session::start(&mut core, rev, Some(rev), &wire(&meta), false).unwrap();
        assert_eq!(late.st.canon(), v.s.confirmed.canon(), "늦게 온 쪽 상태 = 확정 상태 (hwpx {hwpx})");
    }
}

/// 편집 쪽이 미확정 맞춤(빈 칸 문단)과 그 칸에 친 글을 가진 채 저장해도 저장본은 확정 상태다(결정 34). HWPX는 다시
/// 열면 빈 칸 문단의 모양 열쇠가 바뀌어, 상태 사본을 다시 연 사본에 먼저 맞춘 뒤 미확정 편집을 되돌린다.
#[test]
fn a_pending_fix_on_a_wiped_cell_still_saves_the_confirmed_state() {
    for (hwpx, typed) in [(false, false), (true, false), (false, true), (true, true)] {
        let (mut w, mut peers) = group(2, mixed_doc);
        let st = &peers[0].s.st;
        let cell = st.text.0.keys().find(|k| k.starts_with("c:")).unwrap().clone();
        let mut d = Delta::new();
        d.push(DOp::Delete(st.story(&cell).target_len()));
        let wipe = json!({ "seq": 1, "data": { "ops": wire_out(&[text_op(&cell, d)]) } });
        w.log.push((0, 99, wipe));
        let before = cell_texts(&peers[1].core);
        w.deliver(1, &mut peers[1], usize::MAX);
        let e = &mut peers[1];
        assert!(e.s.sc.has_pending(), "편집 쪽은 맞춤을 미확정으로 갖는다");
        if typed {
            // 지워진 칸에 바로 글을 친다(아직 보내지 않음).
            let after = cell_texts(&e.core);
            let n = (0..after.len()).find(|&i| after[i] != before[i]).expect("지워진 칸");
            let (pi, ci, ..) = table_of(&e.core);
            e.core.insert_text_in_cell_native(0, pi, ci, n, 0, 0, "지운 칸에 친 글").unwrap();
            e.s.edited(&mut e.core, false, 0.0);
            assert_eq!(cell_texts(&e.core)[n], "지운 칸에 친 글");
        }
        let confirmed = e.s.confirmed.canon();
        let (bytes, meta, rev, warns) =
            e.s.snapshot(&e.core, hwpx).unwrap_or_else(|err| panic!("hwpx {hwpx} typed {typed}: {err}"));
        assert!(known(&warns), "{warns:?}");
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let late = Session::start(&mut core, rev, Some(rev), &wire(&meta), false).unwrap();
        assert_eq!(late.st.canon(), confirmed, "늦게 온 쪽 상태 = 확정 상태 (hwpx {hwpx} typed {typed})");
    }
}

/// 저장본 서식표에는 확정 상태에 없는 서식(미확정 편집이 만든 것 — 저장할 때 걷어 내도 서식표에는 남는다)이 있을
/// 수 있다. 늦게 온 쪽이 그것을 `k:`로 갖고 있으면 같은 서식을 쓸 때 남에게 서식 내용을 보내지 않아, 받은 쪽이
/// 서식을 찾지 못한다. 숨은 자료가 그 `k:`를 지워 보내 늦게 온 쪽이 서식 내용을 함께 보내게 한다.
#[test]
fn a_format_left_in_the_saved_table_is_sent_by_the_late_joiner() {
    // HWPX는 저장본이 잃은 차이를 show로 싣고 받는 쪽이 문서에 반영한 뒤 다시 잡아 확인한다.
    for (base, hwpx) in [(doc as fn() -> DocumentCore, false), (mixed_hwpx_doc, true)] {
        let bold = r#"{"bold":true}"#;
        let (mut w, mut peers) = group(2, base);
        // 0번의 보내지 않은 굵게: 저장본은 걷어 낸 문서지만 서식표에 그 모양이 남는다.
        let p0 = &mut peers[0];
        p0.core.apply_char_format_native(0, 0, 0, 2, bold).unwrap();
        p0.s.edited(&mut p0.core, false, 0.0);
        let (bytes, meta, rev, warns) = peers[0].s.snapshot(&peers[0].core, hwpx).unwrap();
        assert!(warns.is_empty(), "hwpx {hwpx}: {warns:?}");
        let meta = wire(&meta);
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
        let mut late = Peer { core, s };
        assert!(late.s.take_warns().is_empty());
        assert_eq!(late.s.st.canon(), peers[1].s.confirmed.canon(), "hwpx {hwpx}: 연 상태 = 확정 상태(서식 내용까지)");
        // 늦게 온 쪽이 같은 굵게를 먼저 보낸다: 1번은 0번 편집보다 이것을 먼저 받는다.
        late.core.apply_char_format_native(0, 0, 0, 2, bold).unwrap();
        late.s.edited(&mut late.core, false, 0.0);
        peers.push(late);
        w.seen.push(rev as usize);
        w.collect(2, &mut peers[2], false);
        w.deliver(1, &mut peers[1], usize::MAX);
        healthy(&mut peers[1], 0, "늦게 온 쪽 서식 받기");
        sync(&mut w, &mut peers, 2);
    }
}

/// 조작된 hidden은 얹지 않는다: 멈추지 않고, hidden 없이 연 것과 같은 상태로 열고, 경고를 남긴다.
#[test]
fn a_tampered_hidden_meta_is_refused_whole() {
    let (bytes, meta, rev, base) = hidden_fixture();
    let h = meta["hidden"].clone();
    let n = h["n"].as_u64().unwrap();
    let first = h["ops"][0].clone();
    let with_key = |k: &str| {
        let mut op = first.clone();
        op["key"] = json!(k);
        let mut h = h.clone();
        h["ops"][0] = op;
        h
    };
    // 문서에 보이는 개체(표) 자체를 덮으려는 op.
    let tbl = crate::collab::story::obj_kinds(&base.story(&crate::collab::engine::body_key(
        base.seq_ids(crate::collab::engine::SECS)[0],
    )))
    .into_iter()
    .find(|(_, k)| k == "tbl")
    .unwrap()
    .0;
    let live_obj = {
        let mut h = h.clone();
        h["ops"] = json!([{ "key": format!("o:{tbl}"), "t": "reg", "v": { "b": "", "r": [] } }]);
        h["n"] = json!(1 + h["bins"].as_array().map_or(0, Vec::len));
        h
    };
    // 보이는 표의 열을 다 지우고 행을 바꾸는 op: "다 지워진 표" 예외는 저장본에서도 빈 표일 때만이다(sec S2).
    let emptied = {
        let mut ops: Vec<HwpOp> = base
            .seq_ids(&format!("cols:{tbl}"))
            .into_iter()
            .map(|id| HwpOp::Seq(KeyedSeq { key: format!("cols:{tbl}"), op: SeqOp::Del { i: 0, id } }))
            .collect();
        ops.push(HwpOp::Seq(KeyedSeq { key: format!("rows:{tbl}"), op: SeqOp::Ins { i: 0, id: 900_100, v: json!({}) } }));
        let mut h = h.clone();
        h["n"] = json!(ops.len() + h["bins"].as_array().map_or(0, Vec::len));
        h["ops"] = wire_out(&ops);
        h
    };
    let mut too_many = h.clone();
    too_many["bins"] = json!(vec!["bin:ab"; 100_001]);
    too_many["n"] = json!(100_001 + h["ops"].as_array().unwrap().len());
    // 문서에 보이는 칸의 속성을 바꾸려는 op(꼴은 맞다).
    let live_cell = {
        let lay = crate::collab::table::Layout::of(&base, tbl);
        let (y, x, ..) = lay.anchors[0];
        let k = format!("{}:bf", crate::collab::table::cell_key(lay.rows[y], lay.cols[x]));
        let mut h = h.clone();
        h["ops"] = json!([{ "key": k, "t": "reg", "v": "bf.0" }]);
        h["n"] = json!(1 + h["bins"].as_array().map_or(0, Vec::len));
        h
    };
    // 본문이 쓰는 서식 내용을 지우려는 op.
    let used_format = {
        let body = crate::collab::engine::body_key(base.seq_ids(crate::collab::engine::SECS)[0]);
        let k = crate::collab::engine::used_keys(&base.story(&body)).into_iter().next().unwrap();
        let del = HwpOp::Reg(RegOp { key: format!("{}{k}", crate::collab::formats::K_PREFIX), value: None });
        let mut h = h.clone();
        h["ops"] = wire_out(&[del]);
        h["n"] = json!(1 + h["bins"].as_array().map_or(0, Vec::len));
        h
    };
    // 숨은 표를 상한(칸 수)보다 크게 짓는 op: show로 본문에 꺼내면 여는 쪽이 메모리를 다 쓴다(sec W1).
    let huge_table = {
        let line = |k: &str, n: u64, from: u64| -> Vec<HwpOp> {
            (0..n)
                .map(|i| HwpOp::Seq(KeyedSeq { key: format!("{k}:900001"), op: SeqOp::Ins { i: i as usize, id: from + i, v: json!({}) } }))
                .collect()
        };
        let mut ops = line("rows", 1100, 900_002);
        ops.extend(line("cols", 1000, 910_002));
        let mut h = h.clone();
        h["n"] = json!(ops.len() + h["bins"].as_array().map_or(0, Vec::len));
        h["ops"] = wire_out(&ops);
        h
    };
    // 숨은 표 행 하나에 방 id 범위 밖 id: 연 쪽의 임대 청을 막는다(sec W3).
    let far_id = {
        let op = HwpOp::Seq(KeyedSeq { key: "rows:900001".into(), op: SeqOp::Ins { i: 0, id: 1 << 60, v: json!({}) } });
        let mut h = h.clone();
        h["n"] = json!(1 + h["bins"].as_array().map_or(0, Vec::len));
        h["ops"] = wire_out(&[op]);
        h
    };
    let cases: Vec<(&str, Value, &str)> = vec![
        ("객체가 아님", json!("x"), "객체가 아니다"),
        ("큰 숨은 표", huge_table, "너무 크다"),
        ("보이는 표 비우기", emptied, "보이는 자료를 바꾼다"),
        ("방 밖 id", far_id, "방 밖 id"),
        ("쓰는 서식 지우기", used_format, "쓰는 서식"),
        ("배열 hidden(옛 꼴)", h["ops"].clone(), "객체가 아니다"),
        ("n 없음", { let mut h = h.clone(); h.as_object_mut().unwrap().remove("n"); h }, "n이 없다"),
        ("n 틀림", { let mut h = h.clone(); h["n"] = json!(n + 1); h }, "개수가 맞지 않는다"),
        ("ops 꼴", { let mut h = h.clone(); h["ops"] = json!([{ "bogus": 1 }]); h["n"] = json!(1); h }, "읽지 못했다"),
        ("ops 배열 아님", { let mut h = h.clone(); h["ops"] = json!({}); h }, "ops가 배열이 아니다"),
        ("구역 본문 열쇠", with_key("s:0"), "열쇠 꼴: s:0"),
        ("앞 0 열쇠", with_key("c:01.2"), "열쇠 꼴: c:01.2"),
        ("모르는 열쇠", with_key("zz:1"), "열쇠 꼴: zz:1"),
        ("보이는 개체", live_obj, "보이는"),
        ("보이는 칸", live_cell, "보이는 자료를 바꾼다"),
        ("너무 많음", too_many, "개수가 맞지 않는다"),
        ("그림 열쇠 꼴", { let mut h = h.clone(); h["bins"] = json!(["bin:zz"]); h["n"] = json!(h["ops"].as_array().unwrap().len() + 1); h }, "bins 열쇠 꼴"),
    ];
    for (why, bad, reason) in cases {
        let mut m = meta.clone();
        m["hidden"] = bad;
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let mut s = Session::start(&mut core, rev, Some(0), &m, false)
            .unwrap_or_else(|e| panic!("{why}: 열지 못함 {e}"));
        let warns = s.take_warns();
        assert!(
            warns.iter().any(|w| w.contains("숨은 자료를 쓰지 않았다") && w.contains(reason)),
            "{why}: {warns:?}"
        );
        assert_eq!(s.st, base, "{why}: 아무것도 덮지 않는다");
    }
    // 옛 meta(ids만)·meta 없음은 경고 없이 지금처럼 연다.
    for m in [{ let mut m = meta.clone(); m.as_object_mut().unwrap().remove("hidden"); m }, Value::Null] {
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let mut s = Session::start(&mut core, rev, Some(0), &m, false).unwrap();
        assert!(s.take_warns().is_empty());
    }
}

/// meta가 한도를 넘으면 숨은 자료를 싣지 않는다(저장은 된다).
#[test]
fn hidden_over_the_limit_is_left_out() {
    let (_, meta, ..) = hidden_fixture();
    let ops = wire_in(meta["hidden"]["ops"].clone()).unwrap();
    let c = crate::collab::hidden::Carried { ops, ..Default::default() };
    let mut m = json!({ "ids": [1, 2, 3] });
    assert!(!crate::collab::hidden::attach(&mut m, &c, 64));
    assert_eq!(m, json!({ "ids": [1, 2, 3] }));
    assert!(crate::collab::hidden::attach(&mut m, &c, crate::collab::hidden::META_LIMIT));
    assert!(m.get("hidden").is_some());
}

/// 그림 바이트는 meta에 싣지 않는다: 지운 그림 자료는 열쇠만 싣고 저장본 안의 바이트로 되살린다. 저장본에
/// 없는 그림은 얹지 못한다고 경고한다.
#[test]
fn hidden_pictures_travel_by_reference() {
    let (mut w, mut peers) = group(2, crate::collab::object::tests::object_doc);
    let (pi, ci) = peers[0].core.document.sections[0]
        .paragraphs
        .iter()
        .enumerate()
        .find_map(|(pi, p)| {
            p.controls.iter().position(|c| matches!(c, crate::model::control::Control::Picture(_))).map(|ci| (pi, ci))
        })
        .unwrap();
    act(&mut w, 0, &mut peers[0], |d| {
        d.delete_control_native(0, pi, ci).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    let (bytes, meta, rev, warns) = peers[1].s.snapshot(&peers[1].core, false).unwrap();
    let meta = wire(&meta);
    // 그림 바이트는 싣지 않는다: 개체 값(`b`는 개체 레코드)에도 그림 자료 op에도 없다.
    let text = meta.to_string();
    use base64::Engine as _;
    let pic = base64::engine::general_purpose::STANDARD.encode(png(1));
    assert!(!text.contains(&pic[8..pic.len() - 8]), "그림 바이트가 meta에 없다");
    let ops = meta["hidden"]["ops"].as_array().cloned().unwrap_or_default();
    assert!(ops.iter().all(|o| !o["key"].as_str().unwrap_or("").starts_with("bin:")));
    let bins = meta["hidden"]["bins"].as_array().cloned().unwrap_or_default();
    if bins.is_empty() {
        // 저장본이 쓰지 않는 그림 자료를 버리면: 싣지 못한다고 경고한다(되돌리기로 그 그림은 못 살린다).
        assert!(warns.iter().any(|w| w.starts_with(crate::collab::hidden::LOST_BINS)), "{warns:?}");
    } else {
        assert!(warns.is_empty(), "{warns:?}");
    }
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let mut s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
    assert!(s.take_warns().is_empty());
    if !bins.is_empty() {
        assert!(covers(&s.st, &peers[1].s.confirmed), "그림 자료까지 확정 상태와 같다");
    }
    peers.push(Peer { core, s });
    w.seen.push(0);
    sync(&mut w, &mut peers, 2);
    undo_now(&mut w, 0, &mut peers[0], false);
    sync(&mut w, &mut peers, 2);
    let pics = |c: &DocumentCore| {
        c.document.sections[0]
            .paragraphs
            .iter()
            .flat_map(|p| &p.controls)
            .filter(|c| matches!(c, crate::model::control::Control::Picture(_)))
            .count()
    };
    assert_eq!(pics(&peers[0].core), 1);
    if !bins.is_empty() {
        assert_eq!(pics(&peers[2].core), 1, "늦게 온 쪽도 되돌린 그림을 본다");
    }

    // 저장본에 없는 그림 자료 열쇠: 얹지 못한 수만 경고한다.
    let mut m = meta.clone();
    m["hidden"] = json!({ "v": 2, "n": 1, "ops": [], "bins": ["bin:00112233445566778899aabbccddeeff"] });
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let mut s = Session::start(&mut core, rev, Some(0), &m, false).unwrap();
    let warns = s.take_warns();
    assert!(warns.iter().any(|w| w.starts_with(crate::collab::hidden::LOST_BINS) && w.contains("1개")), "{warns:?}");
}

/// 구역 나누기·합치기는 아직 싣지 못한다(명령이 생기면 다시 본다): 잡을 때 거절해 사용자에게 알리고, 서버 사본으로
/// 다시 열어 문서가 갈라지지 않는다. 남에게는 아무것도 나가지 않는다.
#[test]
fn a_section_split_or_merge_is_refused_with_a_notice_and_no_divergence() {
    for merge in [false, true] {
        let (mut a, mut b) = (peer(doc(), 0, &Value::Null, false), peer(doc(), 0, &Value::Null, false));
        let mut hub = Hub::new(2);
        if merge {
            // 두 구역 문서에서 시작한다.
            for p in [&mut a, &mut b] {
                p.core.split_section_native(0, 1, 0).unwrap();
                p.s = Session::start(&mut p.core, 0, None, &Value::Null, false).unwrap();
            }
        }
        b.core.insert_text_native(0, 0, 0, "B").unwrap();
        b.s.edited(&mut b.core, false, 0.0);
        hub.settle(&mut [&mut a, &mut b]);
        let secs = a.core.document.sections.len();
        if merge {
            a.core.merge_section_native(1).unwrap();
        } else {
            a.core.split_section_native(0, 1, 0).unwrap();
        }
        a.s.edited(&mut a.core, false, 0.0);
        assert!(a.s.resyncing(), "merge {merge}: 거절하고 서버 사본을 청한다");
        let notices = a.s.take_notices();
        assert!(!notices.is_empty(), "merge {merge}: 사용자에게 알린다");
        let out = a.s.take_outbox();
        assert!(out.iter().all(|m| m["type"] != "hwpcraft:collab-changed"), "merge {merge}: 남에게 보내지 않는다");
        assert!(
            out.iter().any(|m| m["type"] == "hwpcraft:collab-resync"
                && m["reason"].as_str().unwrap_or("").contains("구역 수")),
            "merge {merge}: {out:?}"
        );
        // 서버 사본(b의 확정 저장본)으로 다시 열면 b와 같다.
        let (bytes, meta, rev, _) = b.s.snapshot(&b.core, false).unwrap();
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        a.s.reset(&mut core, rev, Some(rev), &meta).unwrap();
        a.core = core;
        assert!(!a.s.resyncing());
        assert_eq!(a.core.document.sections.len(), secs);
        assert_eq!(texts(&a.core), texts(&b.core));
        assert!(same_but_formats(&a.s.st, &b.s.st));
    }
}

/// 남이 보낸 것처럼 묶음 하나를 곧바로 준다(서버가 그대로 퍼뜨린 악성 변경 흉내).
fn hostile(p: &mut Peer, ops: &[HwpOp]) -> Vec<Value> {
    let rev = p.s.rev();
    let m = json!({ "type": "hwpcraft:collab-apply", "changes": [{
        "rev": rev + 1, "baseRev": rev, "own": false, "seq": 1, "data": { "ops": wire_out(ops) }
    }] });
    p.s.message(&mut p.core, &wire(&m), 0.0);
    p.s.take_outbox()
}

/// 표 `tid`의 상태(행·열·칸·표 값·캡션)를 id `nid`로 베낀다. 행·열 id는 `off`만큼 옮긴다.
fn copy_table(st: &mut HwpDoc, tid: u64, nid: u64, off: u64) {
    let rows = st.seq_ids(&rows_key(tid));
    let (tp, xp) = (format!("t:{tid}:"), inner_key(tid, ""));
    let cell = |k: &str| -> Option<String> {
        let rest = k.strip_prefix("c:")?;
        let (rc, prop) = rest.split_once(':').map_or((rest, None), |(a, b)| (a, Some(b)));
        let (r, c) = rc.split_once('.')?;
        let (r, c) = (r.parse::<u64>().ok()?, c.parse::<u64>().ok()?);
        rows.contains(&r)
            .then(|| cell_key(r + off, c + off) + &prop.map(|p| format!(":{p}")).unwrap_or_default())
    };
    let re = |k: &str| -> Option<String> {
        if let Some(n) = k.strip_prefix(&tp) {
            return Some(format!("t:{nid}:{n}"));
        }
        if let Some(n) = k.strip_prefix(&xp) {
            return Some(inner_key(nid, n));
        }
        cell(k)
    };
    let regs: Vec<(String, Value)> =
        st.reg.0.iter().filter_map(|(k, v)| Some((re(k)?, v.clone()))).collect();
    st.reg.0.extend(regs);
    let texts: Vec<(String, Delta)> =
        st.text.0.iter().filter_map(|(k, v)| Some((re(k)?, v.clone()))).collect();
    st.text.0.extend(texts);
    for (from, to) in [(rows_key(tid), rows_key(nid)), (cols_key(tid), cols_key(nid))] {
        let mut s = st.seqs[&from].clone();
        for e in &mut s.0 {
            e.0 += off;
        }
        st.seqs.insert(to, s);
    }
}

/// 표 embed op(본문에서)와 표 id.
fn table_embed(st: &HwpDoc) -> (craft_collab_ot::text::Op, u64) {
    let body = st.story(&body_key(st.seq_ids(SECS)[0]));
    let op = body
        .ops()
        .iter()
        .find(|op| matches!(op, craft_collab_ot::text::Op::Insert { ins: craft_collab_ot::text::Insert::Embed(v), .. } if v["k"] == "tbl"))
        .unwrap()
        .clone();
    let craft_collab_ot::text::Op::Insert { ins: craft_collab_ot::text::Insert::Embed(v), .. } = &op else { unreachable!() };
    let tid = v["o"].as_u64().unwrap();
    (op, tid)
}

/// `d` 앞에 표 `id`의 embed를 넣는다.
fn with_table(d: &Delta, embed: &craft_collab_ot::text::Op, id: u64) -> Delta {
    let mut op = embed.clone();
    if let craft_collab_ot::text::Op::Insert { ins: craft_collab_ot::text::Insert::Embed(v), .. } = &mut op {
        v["o"] = json!(id);
    }
    let mut out = Delta::new();
    out.push(op);
    for o in d.ops() {
        out.push(o.clone());
    }
    out
}

/// 표 `tid`의 첫 칸 열쇠.
fn first_cell(st: &HwpDoc, tid: u64) -> String {
    cell_key(st.seq_ids(&rows_key(tid))[0], st.seq_ids(&cols_key(tid))[0])
}

/// 받은 변경이 구역 수를 바꾸거나, 개체가 제 안에 저를 담거나, 너무 깊게 담으면 멈추지(panic) 않고
/// 받지 않은 채 서버 사본을 청한다. 그 변경을 받지 않은 쪽 저장본으로 다시 열면 함께 계속 편집한다.
/// 같은 로그를 저장본으로 늦게 들어와 다시 받는 쪽도 같다.
#[test]
fn a_bad_id_table_is_refused() {
    let mut a = peer(crate::collab::table::tests::table_doc(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    let (bytes, meta, rev, _) = a.s.snapshot(&a.core, false).unwrap();
    let ids: Vec<u64> = serde_json::from_value(meta["ids"].clone()).unwrap();
    assert!(ids.len() >= 2);
    for (name, bad) in [
        ("겹침", { let mut t = ids.clone(); t[1] = t[0]; t }),
        ("0", { let mut t = ids.clone(); t[0] = 0; t }),
        ("너무 큼", { let mut t = ids.clone(); t[0] = u64::MAX / 2; t }),
        // 방 id(u32)도 `SCRATCH_IDS + 번호`도 아닌 큰 id: 늦게 온 쪽의 임대 청(minFrom)을 막는다(sec W3).
        ("방 밖 id", { let mut t = ids.clone(); t[0] = 1 << 50; t }),
    ] {
        let mut m = meta.clone();
        m["ids"] = serde_json::json!(bad);
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let e = Session::start(&mut core, rev, Some(rev), &m, false).err().unwrap_or_else(|| panic!("{name}: 열렸다"));
        assert!(e.contains("meta.ids"), "{name}: {e}");
    }
    // 고치지 않은 meta는 그대로 열린다.
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    assert!(Session::start(&mut core, rev, Some(rev), &meta, false).is_ok());
}

#[test]
fn a_hostile_change_is_refused_without_a_panic() {
    type Evil = fn(&HwpDoc) -> HwpDoc;
    let cases: [(&str, fn() -> DocumentCore, Evil, &str); 7] = [
        ("너무 큰 표", crate::collab::table::tests::table_doc, |st| {
            let mut e = st.clone();
            let (_, tid) = table_embed(st);
            let rows = e.seqs.get_mut(&rows_key(tid)).unwrap();
            let v = rows.0[0].1.clone();
            rows.0.extend((0..crate::collab::table::MAX_LINES as u64 + 10).map(|i| (800_000_000 + i, v.clone())));
            e
        }, "너무 크다"),
        // 상한(MAX_CELLS) 안이지만 변경 하나로 칸을 9만 개 넘게 늘린다(sec S3).
        ("한 번에 크게 키우기", crate::collab::table::tests::table_doc, |st| {
            let mut e = st.clone();
            let (_, tid) = table_embed(st);
            for (k, from) in [(format!("rows:{tid}"), 800_000_000u64), (format!("cols:{tid}"), 810_000_000)] {
                let line = e.seqs.get_mut(&k).unwrap();
                let v = line.0[0].1.clone();
                line.0.extend((0..300).map(|i| (from + i, v.clone())));
            }
            e
        }, "한 번에 너무 키운다"),
        ("큰 새 표", crate::collab::table::tests::table_doc, |st| {
            let mut e = st.clone();
            let (embed, tid) = table_embed(st);
            let nid = 950_000_000;
            copy_table(&mut e, tid, nid, 100_000_000);
            for (k, from) in [(rows_key(nid), 960_000_000u64), (format!("cols:{nid}"), 970_000_000)] {
                let line = e.seqs.get_mut(&k).unwrap();
                let v = line.0[0].1.clone();
                line.0.extend((0..300).map(|i| (from + i, v.clone())));
            }
            let body = body_key(st.seq_ids(SECS)[0]);
            let d = with_table(&e.story(&body), &embed, nid);
            e.text.0.insert(body, d);
            e
        }, "한 번에 너무 키운다"),
        ("구역 늘리기", doc, |st| {
            let mut e = st.clone();
            let sid = st.seq_ids(SECS)[0];
            let first = e.seqs[SECS].0[0].1.clone();
            e.seqs.get_mut(SECS).unwrap().0.push((999, first));
            e.text.0.insert(body_key(999), st.story(&body_key(sid)));
            e
        }, "구역 수"),
        ("구역 지우기", doc, |st| {
            let mut e = st.clone();
            e.seqs.get_mut(SECS).unwrap().0.clear();
            e
        }, "구역 수"),
        ("제 안에 담기", crate::collab::table::tests::table_doc, |st| {
            let mut e = st.clone();
            let (embed, tid) = table_embed(st);
            let key = first_cell(st, tid);
            e.text.0.insert(key.clone(), with_table(&st.story(&key), &embed, tid));
            e
        }, "제 안에"),
        ("너무 깊게", crate::collab::table::tests::table_doc, |st| {
            let mut e = st.clone();
            let (embed, tid) = table_embed(st);
            let n = MAX_NEST as u64 + 8;
            let id = |i: u64| 900_000_000 + i;
            for i in 0..n {
                copy_table(&mut e, tid, id(i), (i + 1) * 10_000_000);
            }
            for i in 0..n - 1 {
                let key = first_cell(&e, id(i));
                let d = with_table(&e.story(&key), &embed, id(i + 1));
                e.text.0.insert(key, d);
            }
            let body = body_key(st.seq_ids(SECS)[0]);
            let d = with_table(&e.story(&body), &embed, id(0));
            e.text.0.insert(body, d);
            e
        }, "겹보다 깊게"),
    ];
    for (name, base, evil, why) in cases {
        let (mut a, mut b) = (peer(base(), 0, &Value::Null, false), peer(base(), 0, &Value::Null, false));
        let secs = a.core.document.sections.len();
        let ops = state_diff(&a.s.st, &evil(&a.s.st));
        assert!(!ops.is_empty(), "{name}");
        let refused = |p: &mut Peer, who: &str| {
            let out = hostile(p, &ops);
            assert!(p.s.resyncing(), "{name}/{who}: 서버 사본을 청한다");
            assert!(
                out.iter().any(|m| m["type"] == "hwpcraft:collab-resync"
                    && m["reason"].as_str().unwrap_or("").contains(why)),
                "{name}/{who}: {out:?}"
            );
            assert_eq!(p.core.document.sections.len(), secs, "{name}/{who}");
        };
        refused(&mut a, "받은 쪽");
        // 서버 사본을 기다리는 동안 저장은 busy(호스트가 다시 한다).
        assert_eq!(a.s.snapshot(&a.core, false).err().as_deref(), Some(BUSY), "{name}");
        // b는 받지 않았다: 그 저장본으로 늦게 들어온 c도 같은 로그를 받으면 같다.
        let (bytes, meta, rev, _) = b.s.snapshot(&b.core, false).unwrap();
        let mut c = peer(DocumentCore::from_bytes(&bytes).unwrap(), rev, &meta, false);
        refused(&mut c, "늦은 참여");
        // 받지 않은 쪽 저장본으로 다시 열면 함께 계속한다.
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        a.s.reset(&mut core, rev, Some(rev), &meta).unwrap();
        a.core = core;
        assert!(!a.s.resyncing(), "{name}");
        lease(&mut a, 10_000);
        lease(&mut b, 20_000);
        let mut hub = Hub::new(2);
        a.core.insert_text_native(0, 0, 0, "A").unwrap();
        a.s.edited(&mut a.core, false, 0.0);
        b.core.insert_text_native(0, 0, 0, "B").unwrap();
        b.s.edited(&mut b.core, false, 0.0);
        hub.settle(&mut [&mut a, &mut b]);
        assert_eq!(texts(&a.core), texts(&b.core), "{name}");
    }
}

/// 깊이 상한은 받은 묶음 하나가 아니라 문서 전체 깊이로 센다: 묶음마다 상한 아래로 나눠 보내도 쌓인 깊이가
/// 상한을 넘으면 받지 않는다(sec W2).
#[test]
fn nesting_split_over_batches_is_still_limited() {
    let mut p = peer(crate::collab::table::tests::table_doc(), 0, &Value::Null, false);
    let id = |i: u64| 900_000_000 + i;
    // 묶음 하나에 `step`겹씩, 앞 묶음의 가장 안쪽 표 칸에 이어 담는다.
    let step = 8u64;
    let mut refused = false;
    // 베낄 표는 처음 문서의 표(앞 묶음이 본문 앞에 넣은 사슬이 아니라).
    let (embed, tid) = table_embed(&p.s.st);
    for batch in 0..6u64 {
        let st = p.s.st.clone();
        let mut e = st.clone();
        let from = batch * step;
        for i in from..from + step {
            copy_table(&mut e, tid, id(i), (i + 1) * 10_000_000);
        }
        for i in from..from + step - 1 {
            let key = first_cell(&e, id(i));
            let d = with_table(&e.story(&key), &embed, id(i + 1));
            e.text.0.insert(key, d);
        }
        let outer = if batch == 0 { body_key(st.seq_ids(SECS)[0]) } else { first_cell(&e, id(from - 1)) };
        let d = with_table(&e.story(&outer), &embed, id(from));
        e.text.0.insert(outer, d);
        let out = hostile(&mut p, &state_diff(&st, &e));
        if p.s.resyncing() {
            assert!(batch > 0, "첫 묶음({step}겹)은 받는다: {out:?}");
            assert!(
                out.iter().any(|m| m["reason"].as_str().unwrap_or("").contains("겹보다 깊게")),
                "{out:?}"
            );
            refused = true;
            break;
        }
    }
    assert!(refused, "묶음으로 나눠도 {MAX_NEST}겹을 넘기면 받지 않는다");
}

/// 지운 행에만 쓰인 새 글자 모양은 저장본 서식표에 없다. 그 모양을 한 번도 문서에 넣지 않은 쪽(행을 지운 쪽)이
/// 저장해도 숨은 자료가 `k:`를 실어, 늦게 온 쪽이 행 되돌리기를 받을 때 서식을 찾는다.
#[test]
fn a_format_only_in_a_deleted_row_travels_with_the_snapshot() {
    let (mut w, mut peers) = group(2, crate::collab::table::tests::table_doc);
    let (pi, ci, ..) = table_of(&peers[0].core);
    act(&mut w, 0, &mut peers[0], |d| {
        d.apply_char_format_in_cell_native(0, pi, ci, 3, 0, 0, 2, r#"{"bold":true,"italic":true}"#)
            .unwrap();
    });
    act(&mut w, 1, &mut peers[1], |d| {
        d.delete_table_row_native(0, pi, ci, 1).unwrap();
    });
    sync(&mut w, &mut peers, 2);
    let (bytes, meta, rev, warns) = peers[1].s.snapshot(&peers[1].core, false).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    let meta = wire(&meta);
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let s = Session::start(&mut core, rev, Some(0), &meta, false).unwrap();
    let mut late = Peer { core, s };
    assert!(late.s.take_warns().is_empty());
    assert_eq!(late.s.st.canon(), peers[1].s.confirmed.canon(), "연 상태 = 확정 상태(서식까지)");
    peers.push(late);
    w.seen.push(rev as usize);
    undo_now(&mut w, 1, &mut peers[1], false);
    sync(&mut w, &mut peers, 2);
    assert_eq!(table_of(&peers[2].core).2, 2);
}

/// 받은 변경은 바뀐 문단만 다시 조판한다: 문단을 나누고·합치고·여러 개 지운 뒤에도 받은 쪽 화면이 구역 전체를
/// 다시 조판한 것과 쪽마다 같아야 한다(조판 결과가 옛 문단에 머물면 쪽 수·그림이 달라진다).
#[test]
fn a_received_edit_lays_out_like_a_full_rebuild() {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    let line = "받은 변경의 조판이 구역 전체 조판과 같은지 보는 긴 문단입니다. ".repeat(4);
    for i in 0..60 {
        core.insert_text_native(0, i, 0, &line).unwrap();
        core.split_paragraph_native(0, i, line.chars().count(), None).unwrap();
    }
    let bytes = core.export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(2);
    let screens = |c: &DocumentCore| -> Vec<String> {
        (0..c.page_count()).map(|n| c.render_page_svg_native(n).unwrap()).collect()
    };
    let edits: Vec<Box<dyn Fn(&mut DocumentCore)>> = vec![
        Box::new(|c| drop(c.insert_text_native(0, 5, 3, &"넣은 글 ".repeat(30)).unwrap())),
        Box::new(|c| drop(c.split_paragraph_native(0, 10, 7, None).unwrap())),
        Box::new(|c| drop(c.merge_paragraph_native(0, 20).unwrap())),
        Box::new(|c| drop(c.delete_range_native(0, 30, 4, 34, 2, None).unwrap())),
        Box::new(|c| drop(c.delete_text_native(0, 0, 0, 3).unwrap())),
    ];
    for (n, edit) in edits.iter().enumerate() {
        edit(&mut a.core);
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent, "편집 {n}");
        hub.collect(0, &mut a);
        hub.deliver(1, &mut b);
        hub.deliver(0, &mut a);
        assert!(!b.s.resyncing(), "편집 {n}");
        assert_eq!(b.core.document.sections[0].paragraphs.len(), b.core.composed[0].len(), "편집 {n}");
        let got = screens(&b.core);
        b.core.rebuild_section(0);
        let full = screens(&b.core);
        assert_eq!(got.len(), full.len(), "편집 {n}: 쪽 수");
        for (i, (x, y)) in got.iter().zip(&full).enumerate() {
            assert!(x == y, "편집 {n}: {i}쪽 화면이 다르다");
        }
    }
}

/// 받은 쪽 문서의 줄 세로 위치(`LineSeg.vertical_pos`)는 보낸 쪽 편집기가 적은 것과 같아야 한다: 이 값은 쪽
/// 나누기에 쓰이고 저장본에 그대로 들어가니, 다르면 화면도 누가 저장하느냐에 따라 저장본도 갈라진다.
#[test]
fn a_received_edit_keeps_the_senders_line_positions() {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    let line = "보낸 쪽과 받은 쪽의 줄 세로 위치가 같은지 보는 긴 문단입니다. ".repeat(4);
    for i in 0..60 {
        core.insert_text_native(0, i, 0, &line).unwrap();
        core.split_paragraph_native(0, i, line.chars().count(), None).unwrap();
    }
    let bytes = core.export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(2);
    let vpos = |c: &DocumentCore| -> Vec<Vec<i32>> {
        c.document.sections[0]
            .paragraphs
            .iter()
            .map(|p| p.line_segs.iter().map(|l| l.vertical_pos).collect())
            .collect()
    };
    let screens = |c: &DocumentCore| -> Vec<String> {
        (0..c.page_count()).map(|n| c.render_page_svg_native(n).unwrap()).collect()
    };
    let edits: Vec<Box<dyn Fn(&mut DocumentCore)>> = vec![
        Box::new(|c| drop(c.insert_text_native(0, 5, 3, &"넣은 글 ".repeat(30)).unwrap())),
        Box::new(|c| drop(c.split_paragraph_native(0, 10, 7, None).unwrap())),
        Box::new(|c| drop(c.split_paragraph_native(0, 12, 0, None).unwrap())),
        Box::new(|c| drop(c.merge_paragraph_native(0, 20).unwrap())),
        Box::new(|c| drop(c.delete_range_native(0, 30, 4, 34, 2, None).unwrap())),
        Box::new(|c| drop(c.delete_text_native(0, 0, 0, 3).unwrap())),
    ];
    for (n, edit) in edits.iter().enumerate() {
        edit(&mut a.core);
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent, "편집 {n}");
        hub.collect(0, &mut a);
        hub.deliver(1, &mut b);
        hub.deliver(0, &mut a);
        assert!(!b.s.resyncing(), "편집 {n}");
        let (va, vb) = (vpos(&a.core), vpos(&b.core));
        let first = va.iter().zip(&vb).position(|(x, y)| x != y);
        assert!(first.is_none() && va.len() == vb.len(), "편집 {n}: 문단 {first:?}의 줄 세로 위치가 다르다");
        let (sa, sb) = (screens(&a.core), screens(&b.core));
        assert_eq!(sa.len(), sb.len(), "편집 {n}: 쪽 수");
        for (i, (x, y)) in sa.iter().zip(&sb).enumerate() {
            assert!(x == y, "편집 {n}: {i}쪽 화면이 다르다");
        }
    }
}

/// 한 메시지에 변경이 여럿 와도 쪽 나누기는 끝에 한 번이다(W3). 화면은 전체를 다시 짠 것과 같다.
#[test]
fn many_changes_in_one_message_paginate_once() {
    use crate::document_core::queries::rendering::PAGINATIONS;
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    for i in 0..6 {
        core.insert_text_native(0, i, 0, &"한 메시지에 여러 변경을 받는 문단. ".repeat(6)).unwrap();
        core.split_paragraph_native(0, i, 1, None).unwrap();
    }
    let bytes = core.export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(2);
    for i in 0..5 {
        a.core.insert_text_native(0, i, 0, "다").unwrap();
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
        hub.collect(0, &mut a);
        hub.deliver(0, &mut a);
    }
    let before = PAGINATIONS.with(|n| n.get());
    hub.deliver(1, &mut b);
    let n = PAGINATIONS.with(|n| n.get()) - before;
    assert!(!b.s.resyncing());
    assert_eq!(n, 1, "쪽 나누기 횟수");
    assert_eq!(a.s.st.canon(), b.s.st.canon());
    let screens = |c: &DocumentCore| -> Vec<String> {
        (0..c.page_count()).map(|n| c.render_page_svg_native(n).unwrap()).collect()
    };
    let got = screens(&b.core);
    b.core.rebuild_section(0);
    assert!(got == screens(&b.core), "화면이 전체 다시 짠 것과 같다");
}

/// 한 메시지의 변경들은 서식 열쇠 기억을 함께 쓴다(결정 32): 열쇠 -> 번호 표를 변경마다 새로 만들지 않는다. 새 서식·그림이
/// 섞여도 결과는 하나씩 받은 것과 같다.
#[test]
fn many_changes_in_one_message_share_the_format_keys() {
    use crate::collab::formats::REV_BUILDS;
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    for i in 0..6 {
        core.insert_text_native(0, i, 0, &"한 메시지에 여러 변경을 받는 문단. ".repeat(3)).unwrap();
        core.split_paragraph_native(0, i, 1, None).unwrap();
    }
    let bytes = core.export_hwp_native().unwrap();
    let open = || peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    // b는 한 메시지로, c는 변경마다 받는다.
    let (mut a, mut b, mut c) = (open(), open(), open());
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    lease(&mut c, 30_000);
    let mut hub = Hub::new(3);
    let builds = |f: &mut dyn FnMut()| {
        let before = REV_BUILDS.with(|n| n.get());
        f();
        REV_BUILDS.with(|n| n.get()) - before
    };
    let screens = |c: &DocumentCore| -> Vec<String> {
        (0..c.page_count()).map(|n| c.render_page_svg_native(n).unwrap()).collect()
    };

    // 글만 바꾼 변경 5개: 한 메시지로 받아도 표를 만드는 횟수는 변경 하나를 받을 때와 같다.
    let mut one = 0;
    for i in 0..5 {
        a.core.insert_text_native(0, i, 0, "다").unwrap();
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
        hub.collect(0, &mut a);
        hub.deliver(0, &mut a);
        let n = builds(&mut || hub.deliver(2, &mut c));
        if i == 0 {
            one = n;
        }
    }
    let five = builds(&mut || hub.deliver(1, &mut b));
    assert!(one > 0, "변경 하나도 열쇠를 찾는다");
    assert_eq!(five, one, "한 메시지의 변경 5개가 열쇠 -> 번호 표를 새로 만든 횟수");

    // 새 글자 모양·문단 모양·그림을 넣는 변경이 섞인 메시지: 기억을 비우고 다시 셈해 하나씩 받은 것과 같다.
    let edits: [&dyn Fn(&mut DocumentCore); 6] = [
        &|d| drop(d.apply_char_format_native(0, 0, 1, 6, r#"{"bold":true}"#).unwrap()),
        &|d| drop(d.insert_text_native(0, 0, 3, "굵은 글 안").unwrap()),
        &|d| drop(d.insert_picture_native(0, 2, 0, &[], &png(7), 2000, 1500, 2, 2, "png", "", None, None).unwrap()),
        &|d| drop(d.insert_text_native(0, 3, 0, "그림 뒤").unwrap()),
        &|d| drop(d.apply_para_format_native(0, 4, r#"{"alignment":"center"}"#).unwrap()),
        &|d| drop(d.apply_char_format_native(0, 5, 0, 4, r#"{"italic":true}"#).unwrap()),
    ];
    for edit in edits {
        edit(&mut a.core);
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
        hub.collect(0, &mut a);
        hub.deliver(0, &mut a);
        hub.deliver(2, &mut c);
    }
    hub.deliver(1, &mut b);
    assert!(!b.s.resyncing() && !c.s.resyncing());
    assert_eq!(b.s.st.canon(), a.s.st.canon());
    assert_eq!(c.s.st.canon(), a.s.st.canon());
    assert!(screens(&b.core) == screens(&c.core), "한 메시지로 받은 화면이 하나씩 받은 것과 같다");
}

/// 키마다 하는 잡기는 서식표에 새로 생긴 항목만 본다(W2). 새 글자 모양은 그래도 함께 간다.
#[test]
fn a_key_looks_only_at_new_format_entries() {
    use crate::collab::engine::INFO_KEYED;
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    core.insert_text_native(0, 0, 0, "서식표 항목을 세는 문단").unwrap();
    let bytes = core.export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(2);
    let keyed = |p: &mut Peer, f: &dyn Fn(&mut DocumentCore)| {
        f(&mut p.core);
        let before = INFO_KEYED.with(|c| c.get());
        assert_eq!(p.s.edited(&mut p.core, false, 0.0), Edited::Sent);
        INFO_KEYED.with(|c| c.get()) - before
    };
    let total = a.core.document.doc_info.char_shapes.len() + a.core.document.doc_info.para_shapes.len();
    assert!(total > 0);
    keyed(&mut a, &|c| drop(c.insert_text_native(0, 0, 0, "가").unwrap()));
    assert_eq!(keyed(&mut a, &|c| drop(c.insert_text_native(0, 0, 0, "나").unwrap())), 0, "새 항목이 없는 키");
    let n = keyed(&mut a, &|c| drop(c.apply_char_format_native(0, 0, 0, 2, r#"{"fontSize":2345}"#).unwrap()));
    assert!(n >= 1 && n < total, "새 글자 모양만: {n}");
    hub.settle(&mut [&mut a, &mut b]);
    assert_eq!(a.s.st.canon(), b.s.st.canon());
    assert!(b.core.document.doc_info.char_shapes.iter().any(|c| c.base_size == 2345));
}

/// 문단이 많은 문서: 문단마다 글이 다르다.
fn long_doc() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    core.insert_text_native(0, 0, 0, "긴 문서의 문단").unwrap();
    core.split_paragraph_native(0, 0, 8, None).unwrap();
    // 둘째 문단(구역 정의가 없는 문단)을 본으로 글만 바꿔 늘린다.
    let plain = core.document.sections[0].paragraphs[1].clone();
    assert!(plain.controls.is_empty());
    for i in 2..300 {
        let mut p = plain.clone();
        p.text = format!("문단 {i}");
        p.char_offsets = (0..p.text.chars().count() as u32).collect();
        p.char_count = p.text.chars().count() as u32 + 1;
        p.line_segs.clear();
        core.document.sections[0].paragraphs.push(p);
    }
    DocumentCore::from_bytes(&core.export_hwp_native().unwrap()).unwrap()
}

/// 키·받기마다 하는 잡기는 바뀐 문단만 다시 투영한다(2단계, 결정 21). 문단을 넣고 지우고 나누고 합쳐도 같다.
#[test]
fn a_key_projects_only_the_changed_paragraphs() {
    use crate::collab::story::PROJECTED;
    let bytes = long_doc().export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let n = a.core.document.sections[0].paragraphs.len();
    assert!(n >= 300);
    let mut hub = Hub::new(2);
    let counted = |f: &mut dyn FnMut()| {
        let before = PROJECTED.with(|c| c.get());
        f();
        PROJECTED.with(|c| c.get()) - before
    };
    let keyed = |p: &mut Peer, f: &dyn Fn(&mut DocumentCore)| {
        f(&mut p.core);
        let before = PROJECTED.with(|c| c.get());
        assert_eq!(p.s.edited(&mut p.core, false, 0.0), Edited::Sent);
        PROJECTED.with(|c| c.get()) - before
    };
    // 처음 잡기는 기억해 둔 것이 없을 수 있다.
    keyed(&mut a, &|c| drop(c.insert_text_native(0, 0, 0, "가").unwrap()));
    hub.settle(&mut [&mut a, &mut b]);
    let edits: [(&str, &dyn Fn(&mut DocumentCore)); 5] = [
        ("글자", &|c| drop(c.insert_text_native(0, 150, 1, "나").unwrap())),
        ("나누기", &|c| drop(c.split_paragraph_native(0, 100, 2, None).unwrap())),
        ("합치기", &|c| drop(c.merge_paragraph_native(0, 101).unwrap())),
        ("여러 문단 지우기", &|c| drop(c.delete_range_native(0, 10, 1, 13, 1, None).unwrap())),
        ("문단 모양", &|c| drop(c.apply_para_format_native(0, 200, r#"{"alignment":"center"}"#).unwrap())),
    ];
    for (what, f) in edits {
        let k = keyed(&mut a, f);
        assert!(k <= 4, "{what}: 키 하나에 문단 {k}개를 투영했다(전체 {n})");
        hub.collect(0, &mut a);
        let r = counted(&mut || hub.deliver(1, &mut b));
        assert!(r <= 8, "{what}: 받기 하나에 문단 {r}개를 투영했다(전체 {n})");
        hub.settle(&mut [&mut a, &mut b]);
        assert_eq!(texts(&a.core), texts(&b.core), "{what}");
    }
}

/// 서식표가 제자리에서 바뀌면(같은 번호의 글자 모양 값, 스타일 이름) 기억한 문단 투영을 쓰지 않는다: 그 번호를 쓰는
/// 문단의 서식 열쇠가 바뀐다.
#[test]
fn an_in_place_format_change_is_not_hidden_by_the_memo() {
    let bytes = long_doc().export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut hub = Hub::new(2);
    a.core.insert_text_native(0, 0, 0, "가").unwrap();
    assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
    hub.settle(&mut [&mut a, &mut b]);
    let cs = a.core.document.sections[0].paragraphs[7].char_shape_id_at(0).unwrap_or(0) as usize;
    let changes: [(&str, &dyn Fn(&mut DocumentCore)); 2] = [
        ("글자 모양 값", &|c| {
            c.document.doc_info.char_shapes[cs].base_size = 2345;
            c.document.doc_info.char_shapes[cs].raw_data = None;
            c.rebuild_resolved_styles();
        }),
        ("스타일 이름", &|c| {
            let id = c.document.sections[0].paragraphs[7].style_id as usize;
            c.document.doc_info.styles[id].local_name = "고친 이름".into();
            c.document.doc_info.styles[id].raw_data = None;
        }),
    ];
    for (what, f) in changes {
        f(&mut a.core);
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent, "{what}");
        let full = capture(&mut a.s.st.clone(), &mut a.core, &mut Counter(SCRATCH_IDS)).unwrap();
        assert!(full.is_empty(), "{what}: 상태가 처음부터 잡은 것과 다르다 {full:?}");
        hub.settle(&mut [&mut a, &mut b]);
    }
    assert!(b.core.document.doc_info.char_shapes.iter().any(|c| c.base_size == 2345));
    assert!(b.core.document.doc_info.styles.iter().any(|s| s.local_name == "고친 이름"));
}

/// 바뀐 문단만 투영해도 결과는 처음부터 투영한 것과 같다: 무작위 편집(문단 넣기·지우기·합치기·나누기, 칸 글,
/// 메모·그림), 되돌리기, 받기 뒤마다 상태가 문서를 처음부터 잡은 것과 같다.
#[test]
fn an_incremental_capture_matches_a_full_projection() {
    // 개체 문서: 기억한 빈 문단에 개체가 들어와도 다시 투영한다.
    let cases: [(fn() -> DocumentCore, fn(&mut DocumentCore, &mut Rng)); 3] = [
        (crate::collab::engine::tests::base, crate::collab::engine::tests::random_edit),
        (mixed_doc, mixed_edit),
        (crate::collab::object::tests::object_doc, crate::collab::object::tests::object_edit),
    ];
    for (base, edit) in cases {
        for seed in 0..10 {
            let mut rng = Rng::new(seed ^ 0xd1d1_d1d1);
            let (mut w, mut peers) = group(3, base);
            for step in 0..80 {
                let c = rng.below(3);
                let p = &mut peers[c];
                match rng.below(8) {
                    0..=3 => {
                        edit(&mut p.core, &mut rng);
                        p.s.edited(&mut p.core, rng.chance(1, 4), 0.0);
                    }
                    4 => {
                        p.s.undo(&mut p.core, rng.chance(1, 3));
                    }
                    5 => w.collect(c, p, false),
                    _ => w.deliver(c, p, 1 + rng.below(3)),
                }
                healthy(p, seed, &format!("step {step}"));
                if !p.s.waiting() {
                    let full = capture(&mut p.s.st.clone(), &mut p.core, &mut Counter(SCRATCH_IDS)).unwrap();
                    assert!(full.is_empty(), "seed {seed} step {step}: {c}번 상태가 처음부터 잡은 것과 다르다 {full:?}");
                }
            }
            sync(&mut w, &mut peers, 3);
        }
    }
}

/// 받은 칸 글은 편집기 칸 입력처럼 바깥 문단만 다시 조판한다(구역 전체가 아니다). 그래도 화면은 구역 전체를
/// 다시 짠 것과 같아야 한다. 행을 지우는 것처럼 표 구조가 바뀌면 전처럼 구역을 다시 조판하고, 표만 바뀐
/// 받기도 쪽을 다시 나눈다.
#[test]
fn a_received_cell_edit_recomposes_only_its_paragraph() {
    use crate::collab::engine::SECTION_RECOMPOSES;
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    let line = "받은 칸 글의 조판이 구역 전체 조판과 같은지 보는 긴 문단입니다. ".repeat(4);
    for i in 0..40 {
        core.insert_text_native(0, i, 0, &line).unwrap();
        core.split_paragraph_native(0, i, line.chars().count(), None).unwrap();
    }
    core.create_table_native(0, 20, 0, 12, 3).unwrap();
    let bytes = core.export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(2);
    let (pi, ci, ..) = table_of(&a.core);
    let screens = |c: &DocumentCore| -> Vec<String> {
        (0..c.page_count()).map(|n| c.render_page_svg_native(n).unwrap()).collect()
    };
    type Edit = Box<dyn Fn(&mut DocumentCore, usize, usize)>;
    let edits: Vec<(&str, bool, Edit)> = vec![
        ("칸 글 하나", false, Box::new(|c, pi, ci| drop(c.insert_text_in_cell_native(0, pi, ci, 4, 0, 0, "가").unwrap()))),
        (
            "칸 줄이 는다",
            false,
            Box::new(|c, pi, ci| drop(c.insert_text_in_cell_native(0, pi, ci, 7, 0, 0, &"칸 안 긴 글 ".repeat(40)).unwrap())),
        ),
        ("칸 글 지우기", false, Box::new(|c, pi, ci| drop(c.delete_text_in_cell_native(0, pi, ci, 7, 0, 0, 30).unwrap()))),
        ("행 지우기", true, Box::new(|c, pi, ci| drop(c.delete_table_row_native(0, pi, ci, 2).unwrap()))),
    ];
    for (name, heavy, edit) in &edits {
        edit(&mut a.core, pi, ci);
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent, "{name}");
        hub.collect(0, &mut a);
        let before = SECTION_RECOMPOSES.with(|n| n.get());
        hub.deliver(1, &mut b);
        let n = SECTION_RECOMPOSES.with(|n| n.get()) - before;
        hub.deliver(0, &mut a);
        assert!(!b.s.resyncing(), "{name}");
        assert_eq!(n > 0, *heavy, "{name}: 구역 전체 조판 {n}번");
        assert_eq!(cell_texts(&a.core), cell_texts(&b.core), "{name}");
        let got = screens(&b.core);
        b.core.rebuild_section(0);
        let full = screens(&b.core);
        assert_eq!(got.len(), full.len(), "{name}: 쪽 수");
        for (i, (x, y)) in got.iter().zip(&full).enumerate() {
            assert!(x == y, "{name}: {i}쪽 화면이 다르다");
        }
    }
}

/// 칸 글이 늘어 표가 커지면, 잡기 전 높이 맞춤은 그 표의 바깥 문단만 다시 조판한다(구역 전체가 아니다, W1).
/// 화면은 구역 전체를 다시 짠 것과 같고, 받는 쪽도 같은 높이를 받는다.
#[test]
fn a_grown_table_height_recomposes_only_its_paragraph() {
    use crate::document_core::queries::rendering::SECTION_COMPOSES;
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().unwrap();
    let line = "자란 표 높이 맞춤의 조판이 구역 전체 조판과 같은지 보는 긴 문단입니다. ".repeat(4);
    for i in 0..40 {
        core.insert_text_native(0, i, 0, &line).unwrap();
        core.split_paragraph_native(0, i, line.chars().count(), None).unwrap();
    }
    core.create_table_native(0, 20, 0, 12, 3).unwrap();
    let bytes = core.export_hwp_native().unwrap();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(2);
    let (pi, ci, ..) = table_of(&a.core);
    let screens = |c: &DocumentCore| -> Vec<String> {
        (0..c.page_count()).map(|n| c.render_page_svg_native(n).unwrap()).collect()
    };
    let height = |c: &DocumentCore| match &c.document.sections[0].paragraphs[pi].controls[ci] {
        crate::model::control::Control::Table(t) => t.common.height,
        _ => unreachable!(),
    };
    for i in 0..3 {
        let h = height(&a.core);
        a.core.insert_text_in_cell_native(0, pi, ci, 7, 0, 0, &format!("{i} 칸 안에서 줄이 늘어나는 긴 글 ").repeat(30)).unwrap();
        let before = SECTION_COMPOSES.with(|n| n.get());
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
        let n = SECTION_COMPOSES.with(|n| n.get()) - before;
        assert!(height(&a.core) > h, "{i}: 표가 커진다");
        assert_eq!(n, 0, "{i}: 구역 전체 조판");
        hub.collect(0, &mut a);
        hub.deliver(0, &mut a);
        hub.deliver(1, &mut b);
        assert!(!b.s.resyncing());
        assert_eq!(a.s.st.canon(), b.s.st.canon());
        assert_eq!(height(&a.core), height(&b.core));
        let got = screens(&a.core);
        a.core.rebuild_section(0);
        assert!(got == screens(&a.core), "{i}: 화면이 전체 다시 짠 것과 같다");
    }
}

/// 큰 문서에서 키 하나(잡기·보내기)와 받은 변경 하나(반영·맞춤)에 드는 시간. 숫자는 메모(sim-impl-hwp.md)에 적는다.
/// 서식표가 큰 문서(글자 모양 약 2,000개)와 200행 표 하나를 넣어, 표 칸 받기·손댄 큰 표 뒤 키·한 메시지에 변경
/// 여럿·보기 전용 받기·HWPX 저장을 함께 잰다.
/// `cargo test --release -p rhwp --lib big_document_timing -- --ignored --nocapture`
#[test]
#[ignore]
fn big_document_timing() {
    use std::time::{Duration, Instant};
    let (paras, tables, pics, shapes) = (3000usize, 30usize, 40usize, 2000usize);
    let build = || {
        let mut core = DocumentCore::new_empty();
        core.create_blank_document_native().unwrap();
        core.begin_batch_native().unwrap();
        let line = "가나다라마바사아자차카타파하 동시 편집 성능을 재는 긴 문단입니다. ".repeat(3);
        for i in 0..paras {
            core.insert_text_native(0, i, 0, &line).unwrap();
            core.split_paragraph_native(0, i, line.chars().count(), None).unwrap();
        }
        // 오래 고친 공문서처럼 글자 모양이 많다(문단마다 다른 크기).
        for i in 0..shapes {
            core.apply_char_format_native(0, i, 0, 3, &format!(r#"{{"fontSize":{}}}"#, 900 + i)).unwrap();
        }
        for k in 0..tables {
            core.create_table_native(0, 10 + k * 90, 0, 3, 3).unwrap();
        }
        // 큰 표 하나(200행).
        core.create_table_native(0, 2500, 0, 200, 3).unwrap();
        let mut seed = 11u32;
        for k in 0..pics {
            let img = image::RgbImage::from_fn(160, 160, |_, _| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let b = seed.to_le_bytes();
                image::Rgb([b[1], b[2], b[3]])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            core.insert_picture_native(0, 50 + k * 70, 0, &[], &out.into_inner(), 3000, 2000, 160, 160, "png", "그림", None, None)
                .unwrap();
        }
        core.end_batch_native().unwrap();
        // 저장본으로 연 문서처럼(그림은 지연 바이트).
        DocumentCore::from_bytes(&core.export_hwp_native().unwrap()).unwrap()
    };
    // 본문 표들(문단, 컨트롤, 행 수).
    let tables_of = |core: &DocumentCore| -> Vec<(usize, usize, u16)> {
        let mut out = Vec::new();
        for (pi, p) in core.document.sections[0].paragraphs.iter().enumerate() {
            for (ci, c) in p.controls.iter().enumerate() {
                if let crate::model::control::Control::Table(t) = c {
                    out.push((pi, ci, t.row_count));
                }
            }
        }
        out
    };
    let mid = |v: &mut Vec<Duration>| -> String {
        v.sort();
        format!("가운데 {:?} (최소 {:?}, 최대 {:?})", v[v.len() / 2], v[0], v[v.len() - 1])
    };
    let t = Instant::now();
    let base = build();
    let bytes = base.export_hwp_native().unwrap();
    eprintln!(
        "문서: {}쪽, {}KiB, 글자 모양 {}개, 만들기 {:?}",
        base.page_count(),
        bytes.len() / 1024,
        base.document.doc_info.char_shapes.len(),
        t.elapsed()
    );
    let t = Instant::now();
    let mut a = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    eprintln!("세션 시작: {:?}", t.elapsed());
    let mut b = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, false);
    let mut v = peer(DocumentCore::from_bytes(&bytes).unwrap(), 0, &Value::Null, true);
    lease(&mut a, 10_000);
    lease(&mut b, 20_000);
    let mut hub = Hub::new(3);
    let big = *tables_of(&a.core).iter().find(|t| t.2 == 200).unwrap();
    let small = tables_of(&a.core)[0];

    // 1. 본문 키 하나 → 받기(전과 같은 경우).
    let (mut typed, mut keys, mut applies) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..7 {
        let t = Instant::now();
        a.core.insert_text_native(0, 1500, i, "가").unwrap();
        typed.push(t.elapsed());
        let t = Instant::now();
        assert_eq!(a.s.edited(&mut a.core, true, 0.0), Edited::Sent);
        keys.push(t.elapsed());
        hub.collect(0, &mut a);
        let t = Instant::now();
        hub.deliver(1, &mut b);
        applies.push(t.elapsed());
        assert!(!b.s.resyncing());
        hub.deliver(0, &mut a);
        hub.deliver(2, &mut v);
    }
    eprintln!("편집기 글 넣기: {}", mid(&mut typed));
    eprintln!("키 하나 잡기: {}", mid(&mut keys));
    eprintln!("받은 변경 하나: {}", mid(&mut applies));

    // 2. 표 칸 글 하나 → 받기(작은 표 첫 칸, 200행 표 가운데 칸). C1.
    for (name, (pi, ci, rows)) in [("3×3 표", small), ("200행 표", big)] {
        let cell = (rows as usize / 2) * 3;
        let (mut keys, mut applies) = (Vec::new(), Vec::new());
        for i in 0..7 {
            a.core.insert_text_in_cell_native(0, pi, ci, cell, 0, i, "가").unwrap();
            let t = Instant::now();
            assert_eq!(a.s.edited(&mut a.core, true, 0.0), Edited::Sent);
            keys.push(t.elapsed());
            hub.collect(0, &mut a);
            let t = Instant::now();
            hub.deliver(1, &mut b);
            applies.push(t.elapsed());
            assert!(!b.s.resyncing());
            hub.deliver(0, &mut a);
            hub.deliver(2, &mut v);
        }
        eprintln!("{name} 칸 키 하나 잡기: {}", mid(&mut keys));
        eprintln!("{name} 칸 받은 변경 하나: {}", mid(&mut applies));
    }

    // 3. 200행 표를 손댄 뒤 본문 키 하나(받은 쪽 b도 그 표를 다시 흘렸다). W1.
    let mut keys = Vec::new();
    for i in 0..7 {
        b.core.insert_text_native(0, 1600, i, "나").unwrap();
        let t = Instant::now();
        assert_eq!(b.s.edited(&mut b.core, true, 0.0), Edited::Sent);
        keys.push(t.elapsed());
        hub.collect(1, &mut b);
        hub.deliver(0, &mut a);
        hub.deliver(1, &mut b);
        hub.deliver(2, &mut v);
    }
    eprintln!("큰 표 손댄 뒤 본문 키 하나 잡기(받은 쪽): {}", mid(&mut keys));

    // 4. 한 메시지에 변경 5개. W3.
    let mut applies = Vec::new();
    for round in 0..3 {
        for i in 0..5 {
            a.core.insert_text_native(0, 1700 + round, i, "다").unwrap();
            assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
            hub.collect(0, &mut a);
            hub.deliver(0, &mut a);
        }
        let t = Instant::now();
        hub.deliver(1, &mut b);
        applies.push(t.elapsed());
        assert!(!b.s.resyncing());
        hub.deliver(2, &mut v);
    }
    eprintln!("변경 5개 한 메시지 받기: {}", mid(&mut applies));

    // 5. 보기 전용: 칸 안 줄이 늘어 표 높이가 바뀌는 입력을 받기. W3.
    let mut applies = Vec::new();
    let (pi, ci, _) = small;
    let mut fixes = 0;
    for i in 0..7 {
        a.core.insert_text_in_cell_native(0, pi, ci, 4, 0, 0, &format!("{i} 칸 안에서 줄이 늘어나는 긴 글입니다. ").repeat(4)).unwrap();
        assert_eq!(a.s.edited(&mut a.core, false, 0.0), Edited::Sent);
        hub.collect(0, &mut a);
        hub.deliver(0, &mut a);
        hub.deliver(1, &mut b);
        let t = Instant::now();
        hub.deliver(2, &mut v);
        applies.push(t.elapsed());
        assert!(!v.s.resyncing());
        fixes += usize::from(v.s.view_fix);
    }
    eprintln!("보기 전용 받기(칸 높이 바뀜): {} (맞춤 남음 {fixes}/7)", mid(&mut applies));

    // 6. HWPX 저장 한 번(미확정 편집 하나 있음 / 없음). S1.
    let hx = base.export_hwpx_native().unwrap();
    let mut h = peer(DocumentCore::from_bytes(&hx).unwrap(), 0, &Value::Null, false);
    lease(&mut h, 30_000);
    let mut saves = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let (_, meta, _, _) = h.s.snapshot(&h.core, true).unwrap();
        saves.push(t.elapsed());
        assert!(serde_json::to_vec(&meta).unwrap().len() <= crate::collab::hidden::META_LIMIT);
    }
    eprintln!("HWPX 저장(미확정 없음): {}", mid(&mut saves));
    h.core.insert_text_native(0, 1500, 0, "라").unwrap();
    h.s.edited(&mut h.core, false, 0.0);
    let mut saves = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        h.s.snapshot(&h.core, true).unwrap();
        saves.push(t.elapsed());
    }
    eprintln!("HWPX 저장(미확정 하나): {}", mid(&mut saves));
}

// ───── 보이는 차이(meta hidden.show) ─────

/// 숨은 자료 fixture의 hidden에 `show`를 넣는다(`n`도 맞춘다).
fn with_show(h: &Value, show: &[HwpOp]) -> Value {
    let mut h = h.clone();
    h["show"] = wire_out(show);
    h["n"] = json!(
        h["ops"].as_array().map_or(0, Vec::len) + h["bins"].as_array().map_or(0, Vec::len) + show.len()
    );
    h
}

/// 본문 첫 구역 글 열쇠.
fn first_body(st: &HwpDoc) -> String {
    crate::collab::engine::body_key(st.seq_ids(crate::collab::engine::SECS)[0])
}

/// 보이는 차이 조작: 형식 오류·개수 불일치·서식 열쇠 위조·크기 초과·형식 번호. 사본 검사에서 걸리면 아무것도
/// 덮지 않는다(숨은 자료까지 버린다).
#[test]
fn a_tampered_show_is_refused_whole() {
    let (bytes, meta, rev, base) = hidden_fixture();
    let h = meta["hidden"].clone();
    let body = first_body(&base);
    let insert = |d: Delta| text_op(&body, d);
    // 글자 모양 열쇠를 지어낸 글.
    let forged_attr = {
        let mut a = craft_collab_ot::text::Attrs::new();
        a.insert(crate::collab::story::K_CHAR.into(), json!("cs.00000000000000000000000000000000"));
        insert(Delta::new().insert("가", Some(a)))
    };
    // 서식 내용 열쇠를 show로 넣으려는 것(서식은 해시를 보는 ops로만 온다).
    let forged_reg = HwpOp::Reg(RegOp::set("k:cs.00000000000000000000000000000000".to_string(), json!({})));
    let mut oversize = with_show(&h, &[]);
    oversize["show"] = json!(vec![json!({ "t": "reg", "key": "o:1", "v": 1 }); 100_001]);
    oversize["n"] = json!(100_001 + h["ops"].as_array().unwrap().len() + h["bins"].as_array().map_or(0, Vec::len));
    // 숨은 표를 상한(칸 수)보다 크게 짓는 show: 숨은 자료와 같은 표 크기 상한으로 사본 검사에서 거절한다.
    let huge = {
        let line = |k: &str, n: u64, from: u64| -> Vec<HwpOp> {
            (0..n)
                .map(|i| HwpOp::Seq(KeyedSeq { key: format!("{k}:900001"), op: SeqOp::Ins { i: i as usize, id: from + i, v: json!({}) } }))
                .collect()
        };
        let mut ops = line("rows", 1100, 900_002);
        ops.extend(line("cols", 1000, 910_002));
        ops
    };
    let cases: Vec<(&str, Value, &str)> = vec![
        ("큰 표", with_show(&h, &huge), "너무 크다"),
        ("show 배열 아님", { let mut h = with_show(&h, &[]); h["show"] = json!({}); h }, "show가 배열이 아니다"),
        ("show op 꼴", { let mut h = with_show(&h, &[]); h["show"] = json!([{ "bogus": 1 }]); h["n"] = json!(h["n"].as_u64().unwrap() + 1); h }, "show를 읽지 못했다"),
        ("구역 목록", with_show(&h, &[HwpOp::Seq(KeyedSeq { key: crate::collab::engine::SECS.into(), op: SeqOp::Del { i: 0, id: 1 } })]), "show 열쇠 꼴: secs"),
        ("show 개수", { let mut h = with_show(&h, &[forged_attr.clone()]); h["n"] = json!(h["n"].as_u64().unwrap() - 1); h }, "개수가 맞지 않는다"),
        ("서식 열쇠 위조(글)", with_show(&h, &[forged_attr]), "없는 서식"),
        ("서식 열쇠 위조(레지스터)", with_show(&h, &[forged_reg]), "show 열쇠 꼴: k:"),
        ("크기 초과", oversize, "개수가 맞지 않는다"),
        ("글 길이 넘침", with_show(&h, &[insert(Delta::new().retain(1_000_000, None).insert("가", None))]), "hidden.show op"),
        ("형식 번호 없음", { let mut h = h.clone(); h.as_object_mut().unwrap().remove("v"); h }, "형식 번호"),
        ("형식 번호 1", { let mut h = h.clone(); h["v"] = json!(1); h }, "형식 번호"),
    ];
    for (why, bad, reason) in cases {
        let mut m = meta.clone();
        m["hidden"] = bad;
        let mut core = DocumentCore::from_bytes(&bytes).unwrap();
        let before = texts(&core);
        let mut s = Session::start(&mut core, rev, Some(0), &m, false)
            .unwrap_or_else(|e| panic!("{why}: 열지 못함 {e}"));
        let warns = s.take_warns();
        assert!(
            warns.iter().any(|w| w.contains("숨은 자료를 쓰지 않았다") && w.contains(reason)),
            "{why}: {warns:?}"
        );
        assert_eq!(s.st, base, "{why}: 아무것도 덮지 않는다");
        assert_eq!(texts(&core), before, "{why}: 문서도 그대로");
    }
}

/// 상태 사본 검사는 지나도 문서에 반영하지 못하는 보이는 차이(모르는 개체)는 문서가 반쯤 바뀌었을 수 있어
/// 시작하지 않는다(갈라진 채 편집하지 않게). 까닭은 오류에 남는다(호스트가 console에 적고 안내는 그대로).
#[test]
fn a_show_that_cannot_reach_the_document_stops_the_start() {
    let (bytes, meta, rev, base) = hidden_fixture();
    let body = first_body(&base);
    let odd = text_op(&body, Delta::new().insert_embed(json!({ "k": "zz", "o": 9_999 }), None));
    let mut m = meta.clone();
    m["hidden"] = with_show(&meta["hidden"], &[odd]);
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let e = Session::start(&mut core, rev, Some(0), &m, false).err().expect("시작하지 않는다");
    assert!(e.starts_with(&format!("{}:", super::SHOW_FAILED)) && e.contains("보이는 차이를 반영하지 못했다"), "{e}");
}

/// 상태에는 들어가지만 문서가 다르게 담는 show: 반영한 뒤 다시 잡은 문서가 상태와 달라 시작하지 않는다(core W4).
/// 메모를 하나 더 넣되 번호가 이미 있는 메모와 같다: 문서는 받은 뒤 겹친 메모 번호를 다시 매긴다.
#[test]
fn a_show_the_document_holds_differently_stops_the_start() {
    let mut core = crate::collab::object::tests::object_doc();
    let bytes = core.export_hwp_native().unwrap();
    let base = Session::start(&mut core, 0, Some(0), &Value::Null, false).unwrap().st;
    let body = first_body(&base);
    let memo = obj_kinds(&base.story(&body))
        .into_iter()
        .find(|(id, k)| k == "field" && base.text.0.contains_key(&crate::collab::object::inner_key(*id, "memo")))
        .expect("메모")
        .0;
    let new = max_id(&base) + 1;
    let show = [
        HwpOp::Reg(RegOp { key: format!("o:{new}"), value: base.reg.0.get(&format!("o:{memo}")).cloned() }),
        text_op(&body, Delta::new().insert_embed(json!({ "k": "field", "o": new }), None)),
    ];
    let h = with_show(&json!({ "v": 2, "n": 0, "ops": [], "bins": [] }), &show);
    let mut late = DocumentCore::from_bytes(&bytes).unwrap();
    let e = Session::start(&mut late, 0, Some(0), &json!({ "hidden": h }), false).err().expect("시작하지 않는다");
    assert!(e.starts_with(&format!("{}:", super::SHOW_FAILED)) && e.contains("반영한 문서가 상태와 다르다"), "{e}");
}

/// show를 모르는(형식 번호 전) 참가자는 개수가 맞지 않아 hidden 전체를 버린다: `n`은 show까지 센다.
#[test]
fn a_reader_without_show_drops_hidden_that_has_it() {
    let (bytes, meta, rev, base) = hidden_fixture();
    let body = first_body(&base);
    let show = [text_op(&body, Delta::new().insert("가", None))];
    let h = with_show(&meta["hidden"], &show);
    let n = h["n"].as_u64().unwrap() as usize;
    assert_ne!(n, h["ops"].as_array().unwrap().len() + h["bins"].as_array().map_or(0, Vec::len));
    // show를 모르는 참가자가 보는 꼴(show를 읽지 않고 ops·bins만 센다).
    let mut old = h.clone();
    old.as_object_mut().unwrap().remove("show");
    let mut m = meta.clone();
    m["hidden"] = old;
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let mut s = Session::start(&mut core, rev, Some(0), &m, false).unwrap();
    assert!(s.take_warns().iter().any(|w| w.contains("개수가 맞지 않는다")));
    assert_eq!(s.st, base);
}

/// 저장본이 잃은 보이는 차이를 싣고 늦게 온 쪽이 그것을 문서에 반영한다: 저장한 뒤 넣은 글은 저장본에 없지만
/// show로 실려 늦게 온 쪽 문서에도 생긴다.
#[test]
fn a_late_joiner_lands_the_visible_difference() {
    let mut core = mixed_hwpx_doc();
    let bytes = core.export_hwpx_native().unwrap();
    let mut st = Session::start(&mut core, 0, Some(0), &Value::Null, false).unwrap().st;
    core.insert_text_native(0, 0, 0, "보임").unwrap();
    capture(&mut st, &mut core, &mut Counter(SCRATCH_IDS)).unwrap();
    let mut snap = DocumentCore::from_bytes(&bytes).unwrap();
    let (ids, carried, warns) = id_table(&st, &mut snap).unwrap();
    assert!(warns.is_empty(), "{warns:?}");
    assert!(!carried.show.is_empty(), "보이는 차이를 싣는다");
    let mut meta = json!({ "ids": ids });
    assert!(hidden::attach(&mut meta, &carried, hidden::META_LIMIT));
    let meta = wire(&meta);
    let mut late = DocumentCore::from_bytes(&bytes).unwrap();
    let mut s = Session::start(&mut late, 0, Some(0), &meta, false).unwrap();
    assert!(s.take_warns().is_empty());
    assert!(covers(&s.st, &st), "확정 상태와 같다");
    assert_eq!(texts(&late), texts(&core), "문서도 같다");
}

/// 보이는 차이가 보이는 표를 키우는 칸 수 합에는 상한이 있다(core S1·sec S1): 넘으면 저장 쪽은 숨은 자료를
/// 경고와 함께 통째로 싣지 않고, 받는 쪽은 그런 show가 든 hidden을 쓰지 않는다. 시험은 상한을 낮추고, 숨은
/// 자료가 있는 저장본 뒤에 보이는 표에 넣은 행(칸 `nc`개)을 보이는 차이로 만든다.
#[test]
fn a_visible_difference_growing_tables_over_the_cap_is_not_carried() {
    let (bytes, meta, rev, base) = hidden_fixture();
    let mut core = DocumentCore::from_bytes(&bytes).unwrap();
    let mut st = Session::start(&mut core, rev, Some(0), &meta, false).unwrap().st;
    let (pi, ci, _, nc) = table_of(&core);
    core.insert_table_row_native(0, pi, ci, 0, true).unwrap();
    // 방 id로 잡는다(확정 상태처럼): 숨은 자료·show는 방 밖 id를 쓰지 못한다.
    let from = max_id(&st) + 1;
    let row = capture(&mut st, &mut core, &mut Counter(from)).unwrap();
    assert!(row.iter().any(|op| hidden::op_key(op).starts_with("rows:")));
    let save = || {
        let (ids, carried, warns) = id_table(&st, &mut DocumentCore::from_bytes(&bytes).unwrap()).unwrap();
        let mut meta = json!({ "ids": ids });
        assert!(hidden::attach(&mut meta, &carried, hidden::META_LIMIT));
        (meta, carried, warns)
    };
    let capped = |w: &[String]| w.iter().any(|w| w.contains("숨은 자료를 싣지 않았다"));
    let (fits, _, warns) = save();
    assert!(!capped(&warns), "{warns:?}");
    assert!(fits.get("hidden").is_some(), "상한 안이면 숨은 자료를 싣는다");
    {
        let _cap = lower(&hidden::SHOW_CAP, nc as usize - 1);
        let (over, carried, warns) = save();
        assert!(capped(&warns), "{warns:?}");
        assert!(carried.ops.is_empty() && carried.bins.is_empty() && carried.show.is_empty());
        assert!(over.get("hidden").is_none(), "hidden 없이 저장한다: {over}");
    }
    // 받는 쪽: 같은 상한으로 넘는 show를 거절하고 hidden 없이 연다(상한 안이면 거절하지 않는다).
    let mut m = meta.clone();
    m["hidden"] = with_show(&meta["hidden"], &row);
    let open = |cap: usize| {
        let _cap = lower(&hidden::SHOW_CAP, cap);
        let mut late = DocumentCore::from_bytes(&bytes).unwrap();
        Session::start(&mut late, rev, Some(0), &m, false).map(|mut s| (s.take_warns(), s.st))
    };
    let (warns, opened) = open(nc as usize - 1).unwrap();
    assert!(warns.iter().any(|w| w.contains("보이는 표를 너무 키운다")), "{warns:?}");
    assert_eq!(opened, base, "숨은 자료도 얹지 않는다");
    let within = open(nc as usize).map_or_else(|e| vec![e], |(w, _)| w);
    assert!(!within.iter().any(|w| w.contains("너무 키운다")), "{within:?}");
}

/// 저장 쪽 확인 실패: 사본에 반영하지 못하는 보이는 차이는 싣지 않고 경고한다(저장은 보이는 문서로 한다).
#[test]
fn a_visible_difference_that_cannot_land_is_not_carried() {
    let mut core = mixed_hwpx_doc();
    let bytes = core.export_hwpx_native().unwrap();
    let mut st = Session::start(&mut core, 0, Some(0), &Value::Null, false).unwrap().st;
    // 본문 끝(마지막 문단 끝 앞)에 모르는 개체: 다른 개체의 id 맞춤은 그대로다.
    let body = first_body(&st);
    let story = st.story(&body);
    let end = story.target_len() - story.ops().last().unwrap().len();
    let odd = text_op(&body, Delta::new().retain(end, None).insert_embed(json!({ "k": "zz", "o": 9_999 }), None));
    st.apply(&odd).unwrap();
    let mut snap = DocumentCore::from_bytes(&bytes).unwrap();
    let (_, carried, warns) = id_table(&st, &mut snap).unwrap();
    assert!(warns.iter().any(|w| w.contains("보이는 차이") && w.contains("싣지 못했다")), "{warns:?}");
    assert!(carried.show.is_empty());
    assert!(!carried.skipped.is_empty());
}
/// 저장본 글이 확정 상태에 없는 서식을 쓴다(HWPX가 서식 값을 잃어 다시 연 글의 열쇠가 바뀐 경우와 같은 꼴): 숨은
/// 자료는 그 서식을 지우고 show가 글을 확정 상태의 서식으로 고친다. 쓰는지는 show까지 반영한 뒤에 본다(core W1).
#[test]
fn a_saved_format_replaced_by_show_can_be_dropped() {
    let mut saved = mixed_hwpx_doc();
    saved.apply_char_format_native(0, 0, 0, 2, r#"{"bold":true,"italic":true}"#).unwrap();
    let bytes = saved.export_hwpx_native().unwrap();
    let mut core = mixed_hwpx_doc();
    let st = Session::start(&mut core, 0, Some(0), &Value::Null, false).unwrap().st;
    let mut snap = DocumentCore::from_bytes(&bytes).unwrap();
    let (ids, carried, warns) = id_table(&st, &mut snap).unwrap();
    assert!(warns.is_empty(), "저장 쪽 경고 없음: {warns:?}");
    assert!(
        carried.ops.iter().any(|op| matches!(op, HwpOp::Reg(r) if r.value.is_none() && r.key.starts_with(crate::collab::formats::K_PREFIX))),
        "저장본에만 있는 서식을 지운다"
    );
    assert!(!carried.show.is_empty(), "글 모양은 show로 고친다");
    let mut meta = json!({ "ids": ids });
    assert!(hidden::attach(&mut meta, &carried, hidden::META_LIMIT));
    let meta = wire(&meta);
    let mut late = DocumentCore::from_bytes(&bytes).unwrap();
    let mut s = Session::start(&mut late, 0, Some(0), &meta, false).unwrap();
    assert!(s.take_warns().is_empty());
    assert!(covers(&s.st, &st), "확정 상태와 같다: {:?}", state_diff(&s.st, &st));
}

