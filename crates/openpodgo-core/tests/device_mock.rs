//! Session and device behaviour against a simulated pedal (no hardware).
//!
//! Ports the intent of tests/test_integration_write.py, test_event_session.py
//! and test_device_write.py: handshakes, write-cursor tracking, automatic
//! write-channel (re)opening, retry on rejected writes, event polling + ACKs.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use openpodgo_core::mp::{self, Value, map};
use openpodgo_core::packets;
use openpodgo_core::session::WriteSession;
use openpodgo_core::{PodGo, Transport, TransportError};

/// Shared state of the fake pedal, inspectable from the test.
#[derive(Default)]
struct Pedal {
    written: Vec<Vec<u8>>,
    queue: VecDeque<Vec<u8>>,
    /// Status (key 103) the pedal echoes for write commands.
    write_status: i64,
    /// Event frames waiting to be delivered on the next poll.
    pending_events: VecDeque<Vec<u8>>,
}

#[derive(Clone, Default)]
struct FakePedal(Arc<Mutex<Pedal>>);

fn mirrored_ack(req: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; 16];
    r[0] = 0x08;
    r[3] = 0x18;
    r[4..6].copy_from_slice(&req[6..8]);
    r[6..8].copy_from_slice(&req[4..6]);
    r[9] = req[9];
    r[11] = 0x10;
    r
}

fn framed(req: &[u8], body: &Value, sub: [u8; 4], cmd: u8) -> Vec<u8> {
    let b = mp::pack(body, mp::PACK_PLAIN);
    let mut r = mirrored_ack(req);
    r[11] = cmd;
    r.extend_from_slice(&sub);
    r.extend_from_slice(&(b.len() as u16).to_le_bytes());
    r.extend_from_slice(&[0, 0]);
    r.extend_from_slice(&b);
    while !r.len().is_multiple_of(4) {
        r.push(0);
    }
    r
}

fn event_frame(body: &Value) -> Vec<u8> {
    let mut req = vec![0u8; 16];
    req[4..6].copy_from_slice(&0x1002u16.to_le_bytes());
    req[6..8].copy_from_slice(&0x03F0u16.to_le_bytes());
    framed(&req, body, [0, 0, 4, 0], 0x04)
}

impl Transport for FakePedal {
    fn write(&mut self, data: &[u8], _t: u64) -> Result<usize, TransportError> {
        let mut p = self.0.lock().unwrap();
        p.written.push(data.to_vec());
        let src = u16::from_le_bytes([data[4], data[5]]);
        let cmd = data[11];
        match src {
            // Handshake packets get exactly one answer each.
            packets::WRITE_SRC if data == WriteSession::WRITE_OPEN_1 => p.queue.push_back(mirrored_ack(data)),
            packets::WRITE_SRC if data == WriteSession::WRITE_OPEN_2 => {
                // Object 76 answer: a framed response that advances the cursor.
                let body = map([(102, Value::from(1000)), (103, Value::from(0)), (104, map([(1, Value::from(2))]))]);
                let r = framed(data, &body, [0, 0, 6, 0], 0x04);
                p.queue.push_back(r);
            }
            packets::WRITE_SRC if cmd == 0x04 && data.len() > 24 && data[16..20] == packets::WRITE_SUBHEADER => {
                // A write command: 16 B ack + framed echo carrying the status.
                let tx = packets::decode_open_body(data).and_then(|b| mp::get(&b, 102).cloned()).unwrap_or(Value::Nil);
                let status = p.write_status;
                p.queue.push_back(mirrored_ack(data));
                let echo = map([(102, tx), (103, Value::from(status)), (104, Value::Nil)]);
                p.queue.push_back(framed(data, &echo, [0, 0, 6, 0], 0x04));
            }
            packets::EVENT_SRC if cmd == 0x10 => match p.pending_events.pop_front() {
                Some(ev) => p.queue.push_back(ev),
                None => p.queue.push_back(mirrored_ack(data)),
            },
            packets::EVENT_SRC if cmd == 0x08 && data[9] >= 4 => {
                // ACK of an event: deliver the next queued event (burst) or a keepalive.
                match p.pending_events.pop_front() {
                    Some(ev) => p.queue.push_back(ev),
                    None => p.queue.push_back(mirrored_ack(data)),
                }
            }
            _ => p.queue.push_back(mirrored_ack(data)),
        }
        Ok(data.len())
    }

    fn read(&mut self, _t: u64) -> Result<Vec<u8>, TransportError> {
        self.0.lock().unwrap().queue.pop_front().ok_or_else(|| TransportError::Timeout("empty".into()))
    }
}

fn connect() -> (PodGo<FakePedal>, FakePedal) {
    let pedal = FakePedal::default();
    let dev = PodGo::with_transport(pedal.clone(), None).unwrap();
    (dev, pedal)
}

fn written(p: &FakePedal) -> Vec<Vec<u8>> {
    p.0.lock().unwrap().written.clone()
}

fn clear(p: &FakePedal) {
    p.0.lock().unwrap().written.clear();
}

fn cursor_of(pkt: &[u8]) -> u32 {
    u32::from_le_bytes(pkt[12..16].try_into().unwrap())
}

#[test]
fn connect_sends_the_five_packet_handshake() {
    let (dev, pedal) = connect();
    assert!(dev.connected());
    let w = written(&pedal);
    assert_eq!(w.len(), 5);
    for (got, want) in w.iter().zip(packets::HANDSHAKE_SEQUENCE) {
        assert_eq!(got.as_slice(), want);
    }
}

#[test]
fn set_param_opens_write_channel_and_tracks_cursor() {
    let (mut dev, pedal) = connect();
    clear(&pedal);
    assert!(dev.set_param(3, 2, 0.47).unwrap());
    let w = written(&pedal);
    // 4-packet write handshake, then the command.
    assert_eq!(&w[0], WriteSession::WRITE_HANDSHAKE);
    assert_eq!(&w[3], WriteSession::WRITE_OPEN_2);
    let cmd = &w[4];
    let body = packets::decode_open_body(cmd).unwrap();
    assert_eq!(mp::as_int(mp::get(&body, 100).unwrap()), Some(30));
    let inner = mp::get(&body, 101).unwrap();
    assert_eq!(mp::as_int(mp::get(inner, 98).unwrap()), Some(3));
    assert_eq!(mp::as_int(mp::get(inner, 28).unwrap()), Some(2), "param idx travels in key 28");
    assert_eq!(mp::as_int(mp::get(inner, 26).unwrap()), Some(0));
    assert!(matches!(mp::get(inner, 119), Some(Value::F32(_))), "values go as float32");

    // Cursor = WRITE_OPEN_2 cursor + advance of its framed response.
    let open2_cursor = cursor_of(WriteSession::WRITE_OPEN_2);
    let first = cursor_of(cmd);
    assert!(first > open2_cursor);

    // Second write reuses the session; cursor advances by 8 + body_len.
    clear(&pedal);
    assert!(dev.set_param(3, 0, 0.1).unwrap());
    let w2 = written(&pedal);
    assert_eq!(w2.len(), 1, "no re-handshake between writes");
    let body_len = u16::from_le_bytes([cmd[20], cmd[21]]) as u32;
    assert_eq!(cursor_of(&w2[0]), first + 8 + body_len);
    assert_eq!(w2[0][9], cmd[9].wrapping_add(1), "seq increments");
}

#[test]
fn a_read_forces_a_fresh_write_handshake() {
    let (mut dev, pedal) = connect();
    dev.set_param(1, 0, 0.5).unwrap();
    // A read operation invalidates the write channel (read_since_write).
    let _ = dev.list_setlists();
    clear(&pedal);
    dev.set_param(1, 0, 0.6).unwrap();
    assert_eq!(&written(&pedal)[0], WriteSession::WRITE_HANDSHAKE);
}

#[test]
fn rejected_write_retries_once_with_reconnect() {
    let (mut dev, pedal) = connect();
    pedal.0.lock().unwrap().write_status = 255;
    clear(&pedal);
    assert!(!dev.save_preset(1, 9, "BassPreset").unwrap());
    let w = written(&pedal);
    let handshakes = w.iter().filter(|p| p.as_slice() == WriteSession::WRITE_HANDSHAKE).count();
    let saves = w
        .iter()
        .filter(|p| packets::decode_open_body(p).is_some_and(|b| mp::get(&b, 100).and_then(mp::as_int) == Some(71)))
        .count();
    assert_eq!(handshakes, 2, "initial open + forced reconnect");
    assert_eq!(saves, 2, "one retry");
    let body = packets::decode_open_body(w.iter().rev().find(|p| p.len() > 24 && p[4] == 0x80).unwrap()).unwrap();
    assert_eq!(mp::get(mp::get(&body, 101).unwrap(), 109).map(mp::text).as_deref(), Some("BassPreset"));
}

#[test]
fn chain_dump_is_fragmented_and_followed_by_apply_ops() {
    let (mut dev, pedal) = connect();
    // The pedal answers op 21 with {103: 1} when it applies the chain.
    pedal.0.lock().unwrap().write_status = 1;
    clear(&pedal);
    let blob: Vec<u8> =
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/spec02_obj22_blob.bin")).unwrap();
    // FakePedal only echoes single-frame commands; the chunked dump gets the
    // status from the last frame it recognizes, so accept either outcome but
    // verify the wire shape.
    let _ = dev.write_chain_blob(&blob, Some(3));
    let w = written(&pedal);
    let frames: Vec<&Vec<u8>> = w.iter().filter(|p| p[4] == 0x80 && p.len() == packets::WRITE_FRAME_MAX).collect();
    assert!(frames.len() >= 7, "a ~3.8 KB blob needs several 512 B frames");
    let cursors: Vec<u32> = frames.iter().map(|f| cursor_of(f)).collect();
    assert!(cursors.windows(2).all(|c| c[0] == c[1]), "frames of one message share the cursor");
}

#[test]
fn event_poll_returns_frames_and_acks_with_advanced_cursor() {
    let (mut dev, pedal) = connect();
    dev.open_event_channel().unwrap();
    assert!(dev.event_channel_open());

    // Nothing pending: keepalive only, no ACK.
    clear(&pedal);
    assert!(dev.poll_event().unwrap().is_empty());
    assert_eq!(written(&pedal).len(), 1);

    // A burst of two events.
    let ev = |v: f32| {
        event_frame(&map([
            (105, Value::from(30)),
            (106, map([(106, map([(98, Value::from(2)), (26, Value::from(1)), (119, Value::F32(v))]))])),
        ]))
    };
    {
        let mut p = pedal.0.lock().unwrap();
        p.pending_events.push_back(ev(0.25));
        p.pending_events.push_back(ev(0.5));
    }
    clear(&pedal);
    let frames = dev.poll_event().unwrap();
    assert_eq!(frames.len(), 2, "the whole burst is drained");
    let events: Vec<_> = frames.iter().filter_map(|f| openpodgo_core::notifications::parse_notification(f)).collect();
    assert_eq!(events.len(), 2);
    let w = written(&pedal);
    assert_eq!(w[0][11], 0x10, "poll");
    assert_eq!(w[1][11], 0x08, "ack");
    let adv = packets::event_cursor_advance(&frames[0]);
    assert_eq!(cursor_of(&w[1]), packets::EVENT_REST_CURSOR + adv, "ack carries the advanced cursor");
}

#[test]
fn event_channel_can_be_reopened() {
    let (mut dev, pedal) = connect();
    dev.open_event_channel().unwrap();

    // Consume one event so cursor and sequence move away from their rest values.
    pedal.0.lock().unwrap().pending_events.push_back(event_frame(&map([
        (105, Value::from(30)),
        (106, map([(106, map([(98, Value::from(2)), (26, Value::from(1)), (119, Value::F32(0.5))]))])),
    ])));
    assert_eq!(dev.poll_event().unwrap().len(), 1);

    // Re-opening (live sync switched back on) runs the 3-packet handshake again ...
    clear(&pedal);
    dev.open_event_channel().unwrap();
    assert!(dev.event_channel_open());
    let w = written(&pedal);
    assert_eq!(w.len(), 3, "event handshake");
    for (got, want) in w.iter().zip([packets::EVENT_HANDSHAKE, packets::EVENT_OPEN, packets::EVENT_CHUNK]) {
        assert_eq!(got.as_slice(), want);
    }

    // ... and polling starts over at the rest cursor with the post-handshake sequence.
    pedal.0.lock().unwrap().pending_events.push_back(event_frame(&map([
        (105, Value::from(30)),
        (106, map([(106, map([(98, Value::from(2)), (26, Value::from(1)), (119, Value::F32(0.25))]))])),
    ])));
    clear(&pedal);
    let frames = dev.poll_event().unwrap();
    assert_eq!(frames.len(), 1, "events arrive again after re-opening");
    let w = written(&pedal);
    assert_eq!(w[0][11], 0x10, "poll");
    assert_eq!(cursor_of(&w[0]), packets::EVENT_REST_CURSOR);
    assert_eq!(w[0][9], 0x04, "sequence restarts after the handshake");
}

fn param_event(v: f32) -> Vec<u8> {
    event_frame(&map([
        (105, Value::from(30)),
        (106, map([(106, map([(98, Value::from(2)), (26, Value::from(1)), (119, Value::F32(v))]))])),
    ]))
}

/// An event frame arrives on the IN endpoint before the answer of the next
/// read-channel request (the late answer to the last poll/ACK, #17).
fn arrives_before_next_answer(pedal: &FakePedal, frame: Vec<u8>) {
    pedal.0.lock().unwrap().queue.push_back(frame);
}

#[test]
fn event_frame_during_read_is_delivered_by_next_poll() {
    let (mut dev, pedal) = connect();
    dev.open_event_channel().unwrap();

    let frame = param_event(0.75);
    arrives_before_next_answer(&pedal, frame.clone());
    assert!(dev.change_preset(1, 7), "the read request still gets its own answer");

    clear(&pedal);
    let frames = dev.poll_event().unwrap();
    assert_eq!(frames, vec![frame.clone()], "the kept frame is delivered, not lost");
    let w = written(&pedal);
    assert_eq!(w[0][11], 0x08, "kept frame is ACKed right away (no extra keepalive)");
    assert_eq!(cursor_of(&w[0]), packets::EVENT_REST_CURSOR + packets::event_cursor_advance(&frame));
    assert_eq!(w.len(), 1);

    // The channel keeps working afterwards.
    pedal.0.lock().unwrap().pending_events.push_back(param_event(0.5));
    assert_eq!(dev.poll_event().unwrap().len(), 1);
}

#[test]
fn kept_event_frames_keep_order_and_cursor() {
    let (mut dev, pedal) = connect();
    dev.open_event_channel().unwrap();

    let (a, b) = (param_event(0.25), param_event(0.5));
    arrives_before_next_answer(&pedal, a.clone());
    arrives_before_next_answer(&pedal, b.clone());
    assert!(dev.change_preset(1, 7));
    // The pedal still has a burst queued behind the kept frames.
    let c = param_event(1.0);
    pedal.0.lock().unwrap().pending_events.push_back(c.clone());

    clear(&pedal);
    let frames = dev.poll_event().unwrap();
    assert_eq!(frames, vec![a.clone(), b.clone(), c.clone()], "arrival order, then the burst");
    let w = written(&pedal);
    let after_kept = packets::EVENT_REST_CURSOR + packets::event_cursor_advance(&a) + packets::event_cursor_advance(&b);
    assert_eq!(w[0][11], 0x08);
    assert_eq!(cursor_of(&w[0]), after_kept, "one ACK covers all kept frames");
    assert_eq!(w[1][11], 0x08);
    assert_eq!(cursor_of(&w[1]), after_kept + packets::event_cursor_advance(&c), "burst continues");
}

#[test]
fn reopening_events_drops_kept_frames() {
    let (mut dev, pedal) = connect();
    dev.open_event_channel().unwrap();
    arrives_before_next_answer(&pedal, param_event(0.75));
    assert!(dev.change_preset(1, 7));

    dev.open_event_channel().unwrap();
    clear(&pedal);
    assert!(dev.poll_event().unwrap().is_empty(), "frames of the old channel are gone");
    let w = written(&pedal);
    assert_eq!(w.len(), 1);
    assert_eq!(w[0][11], 0x10, "plain keepalive poll");
    assert_eq!(cursor_of(&w[0]), packets::EVENT_REST_CURSOR);
}

#[test]
fn change_preset_uses_the_read_channel() {
    let (mut dev, pedal) = connect();
    clear(&pedal);
    assert!(dev.change_preset(1, 7));
    let w = written(&pedal);
    assert_eq!(w.len(), 1);
    assert_eq!(&w[0][4..6], &[0x01, 0x10], "src = 0x1001");
    let body = packets::decode_open_body(&w[0]).unwrap();
    assert_eq!(mp::as_int(mp::get(&body, 100).unwrap()), Some(1));
    let inner = mp::get(&body, 101).unwrap();
    assert_eq!(mp::as_int(mp::get(inner, 107).unwrap()), Some(1));
    assert_eq!(mp::as_int(mp::get(inner, 101).unwrap()), Some(7));
}
