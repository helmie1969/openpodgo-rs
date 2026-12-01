//! USB bulk transport layer for the POD Go vendor interface.
//!
//! Implements device opening, vendor-specific interface claim, and the bulk
//! write/read helpers with the strict request→response pattern and the
//! "stale data drain" described in <https://github.com/allansomensi/openhx>.
//!
//! The [`Transport`] trait abstracts the wire so sessions and the device API
//! can be tested offline with a scripted mock.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use rusb::{Direction, TransferType, UsbContext};

/// Line 6 Vendor ID.
pub const VENDOR_ID: u16 = 0x0E41;

/// Known PIDs of the Helix/HX family (reference). The POD Go PID is
/// autodetected: any Line 6 device exposing a vendor-specific interface with a
/// pair of bulk endpoints is a candidate.
pub const KNOWN_PRODUCT_IDS: &[(u16, &str)] =
    &[(0x4247, "POD Go"), (0x4246, "HX Stomp"), (0x4253, "HX Stomp XL"), (0x5055, "HX Stomp (alt)")];

pub const USB_CLASS_VENDOR_SPECIFIC: u8 = 0xFF;
pub const READ_BUFFER: usize = 512;
pub const OP_TIMEOUT_MS: u64 = 2000;
pub const DRAIN_TIMEOUT_MS: u64 = 50;

/// Failure in the USB transport layer.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error(
        "No Line 6 device with a vendor interface found (VID {VENDOR_ID:#06x}). \
         Is the POD Go connected and powered on?"
    )]
    NotFound,
    #[error("Line 6 device found but without a vendor interface with bulk endpoints")]
    NoVendorInterface,
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("USB error: {0}")]
    Usb(String),
    #[error("device not open")]
    Closed,
}

impl TransportError {
    pub fn is_timeout(&self) -> bool {
        matches!(self, TransportError::Timeout(_))
    }
}

/// USB identity and topology of the found device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product_name: String,
    pub interface: u8,
    pub ep_out: u8,
    pub ep_in: u8,
}

impl std::fmt::Display for DeviceInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ({:04x}:{:04x}) iface={} out={:#04x} in={:#04x}",
            self.product_name, self.vendor_id, self.product_id, self.interface, self.ep_out, self.ep_in
        )
    }
}

/// Byte-level link to the device. Implemented by [`UsbTransport`] and by test mocks.
pub trait Transport: Send {
    /// Write one packet to the bulk OUT endpoint.
    fn write(&mut self, data: &[u8], timeout_ms: u64) -> Result<usize, TransportError>;
    /// Read one packet from the bulk IN endpoint.
    fn read(&mut self, timeout_ms: u64) -> Result<Vec<u8>, TransportError>;

    /// Drain residual IN data from a previous improperly closed session.
    /// Returns the number of drained packets.
    fn drain(&mut self, timeout_ms: u64) -> usize {
        drain_with(self, timeout_ms, |_| {})
    }

    /// CHANNEL-FILTERED request→response.
    ///
    /// The IN EP is shared by the logical channels (read 0x03EF, write 0x03ED,
    /// events 0x03F0) and the device pushes unsolicited packets. The
    /// legitimate response mirrors the request's src/dst:
    /// `IN[4:8] == OUT[6:8] + OUT[4:6]`. Packets from other channels are
    /// discarded until it is found or the timeout expires.
    fn request(&mut self, data: &[u8], timeout_ms: u64) -> Result<Vec<u8>, TransportError> {
        request_with(self, data, timeout_ms, |_| {})
    }
}

/// True for a data frame of the event channel (src 0x03F0, cmd 0x04): a pedal
/// event that must be ACKed, unlike keepalive/ack answers of that channel.
pub fn is_event_data(pkt: &[u8]) -> bool {
    pkt.len() >= 12 && pkt[4..6] == [0xF0, 0x03] && pkt[11] == 0x04
}

/// Command byte of a packet, for log lines.
fn cmd_of(pkt: &[u8]) -> Option<u8> {
    pkt.get(11).copied()
}

/// [`Transport::drain`]; every drained packet is handed to `other`.
fn drain_with<T: Transport + ?Sized>(t: &mut T, timeout_ms: u64, mut other: impl FnMut(Vec<u8>)) -> usize {
    let mut drained = 0;
    while let Ok(pkt) = t.read(timeout_ms) {
        log::debug!("drain: packet from channel {:02x?} cmd {:02x?}", pkt.get(4..8), cmd_of(&pkt));
        other(pkt);
        drained += 1;
        if drained > 10_000 {
            break; // safety net against a device that never stops talking
        }
    }
    if drained > 0 {
        log::debug!("drained {drained} residual packets");
    }
    drained
}

/// [`Transport::request`]; packets from other channels are handed to `other`.
fn request_with<T: Transport + ?Sized>(
    t: &mut T,
    data: &[u8],
    timeout_ms: u64,
    mut other: impl FnMut(Vec<u8>),
) -> Result<Vec<u8>, TransportError> {
    let expected: Option<[u8; 4]> = (data.len() >= 8).then(|| [data[6], data[7], data[4], data[5]]);
    t.write(data, timeout_ms)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now()).as_millis().max(1) as u64;
        let resp = t.read(remaining)?;
        match expected {
            None => return Ok(resp),
            Some(_) if resp.len() < 8 => return Ok(resp),
            Some(exp) if resp[4..8] == exp => return Ok(resp),
            Some(exp) => {
                log::debug!(
                    "request: discarded packet from channel {:02x?} cmd {:02x?} (expected {:02x?})",
                    &resp[4..8],
                    cmd_of(&resp),
                    exp
                );
                other(resp);
                if Instant::now() >= deadline {
                    return Err(TransportError::Timeout(format!(
                        "no response from channel {exp:02x?} within {timeout_ms} ms \
                         (only packets from other channels arrived)"
                    )));
                }
            }
        }
    }
}

/// Transport wrapper that does not lose pedal events.
///
/// Read/write requests and drains discard packets of other channels. An event
/// data frame among them (typically the late answer to the last event poll or
/// ACK) would never be ACKed, and the pedal then stops sending events (#17).
/// Such frames are kept here instead and handed to the next event poll.
#[derive(Debug)]
pub struct EventDemux<T: Transport> {
    inner: T,
    kept: VecDeque<Vec<u8>>,
}

impl<T: Transport> EventDemux<T> {
    pub fn new(inner: T) -> Self {
        Self { inner, kept: VecDeque::new() }
    }

    pub fn inner_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    /// Event frames kept since the last call, in arrival order.
    pub fn take_kept(&mut self) -> Vec<Vec<u8>> {
        self.kept.drain(..).collect()
    }

    /// Forget kept frames (the event channel is re-opened).
    pub fn clear_kept(&mut self) {
        if !self.kept.is_empty() {
            log::debug!("dropping {} kept event frames (event channel re-opened)", self.kept.len());
        }
        self.kept.clear();
    }

    fn keep(kept: &mut VecDeque<Vec<u8>>, pkt: Vec<u8>) {
        if is_event_data(&pkt) {
            log::debug!("kept event frame for the next poll (cmd {:02x?})", cmd_of(&pkt));
            kept.push_back(pkt);
        }
    }
}

impl<T: Transport> Transport for EventDemux<T> {
    fn write(&mut self, data: &[u8], timeout_ms: u64) -> Result<usize, TransportError> {
        self.inner.write(data, timeout_ms)
    }

    fn read(&mut self, timeout_ms: u64) -> Result<Vec<u8>, TransportError> {
        self.inner.read(timeout_ms)
    }

    fn drain(&mut self, timeout_ms: u64) -> usize {
        let kept = &mut self.kept;
        drain_with(&mut self.inner, timeout_ms, |p| Self::keep(kept, p))
    }

    fn request(&mut self, data: &[u8], timeout_ms: u64) -> Result<Vec<u8>, TransportError> {
        let kept = &mut self.kept;
        request_with(&mut self.inner, data, timeout_ms, |p| Self::keep(kept, p))
    }
}

impl<T: Transport + ?Sized> Transport for Box<T> {
    fn write(&mut self, data: &[u8], timeout_ms: u64) -> Result<usize, TransportError> {
        (**self).write(data, timeout_ms)
    }
    fn read(&mut self, timeout_ms: u64) -> Result<Vec<u8>, TransportError> {
        (**self).read(timeout_ms)
    }
}

fn usb_err(e: rusb::Error) -> TransportError {
    match e {
        rusb::Error::Timeout => TransportError::Timeout("USB timeout".into()),
        other => TransportError::Usb(other.to_string()),
    }
}

/// Returns `(interface, ep_out, ep_in)` of the first vendor-specific interface
/// with a bulk OUT and a bulk IN endpoint.
fn find_vendor_interface<T: UsbContext>(dev: &rusb::Device<T>) -> Option<(u8, u8, u8)> {
    let n_cfg = dev.device_descriptor().ok()?.num_configurations();
    for i in 0..n_cfg {
        let Ok(cfg) = dev.config_descriptor(i) else { continue };
        for intf in cfg.interfaces() {
            for desc in intf.descriptors() {
                if desc.class_code() != USB_CLASS_VENDOR_SPECIFIC {
                    continue;
                }
                let (mut ep_out, mut ep_in) = (None, None);
                for ep in desc.endpoint_descriptors() {
                    if ep.transfer_type() != TransferType::Bulk {
                        continue;
                    }
                    match ep.direction() {
                        Direction::Out => ep_out = Some(ep.address()),
                        Direction::In => ep_in = Some(ep.address()),
                    }
                }
                if let (Some(o), Some(i)) = (ep_out, ep_in) {
                    return Some((desc.interface_number(), o, i));
                }
            }
        }
    }
    None
}

/// Bulk connection to a POD Go / Helix device via its vendor interface.
pub struct UsbTransport {
    handle: rusb::DeviceHandle<rusb::Context>,
    info: DeviceInfo,
    detached_kernel: bool,
}

impl UsbTransport {
    /// Locate, open and claim the device.
    pub fn open() -> Result<Self, TransportError> {
        let ctx = rusb::Context::new().map_err(usb_err)?;
        let devices = ctx.devices().map_err(usb_err)?;
        let candidates: Vec<_> = devices
            .iter()
            .filter_map(|d| {
                let desc = d.device_descriptor().ok()?;
                (desc.vendor_id() == VENDOR_ID).then_some((d, desc.product_id()))
            })
            .collect();
        if candidates.is_empty() {
            return Err(TransportError::NotFound);
        }
        // Prefer known PIDs; otherwise any Line 6 with a vendor interface.
        let known = |pid: u16| KNOWN_PRODUCT_IDS.iter().any(|(p, _)| *p == pid);
        let pick = candidates
            .iter()
            .filter(|(_, pid)| known(*pid))
            .chain(candidates.iter())
            .find_map(|(d, pid)| find_vendor_interface(d).map(|f| (d.clone(), *pid, f)));
        let Some((dev, pid, (interface, ep_out, ep_in))) = pick else {
            return Err(TransportError::NoVendorInterface);
        };

        let handle = dev.open().map_err(usb_err)?;
        let mut detached_kernel = false;
        if let Ok(true) = handle.kernel_driver_active(interface) {
            log::info!("Detaching kernel driver from interface {interface}");
            match handle.detach_kernel_driver(interface) {
                Ok(()) => detached_kernel = true,
                Err(e) => log::debug!("detach_kernel_driver not applicable: {e}"),
            }
        }
        if let Err(e) = handle.set_active_configuration(1) {
            // Already configured by the kernel: continue.
            log::debug!("set_configuration(1): {e}");
        }
        handle.claim_interface(interface).map_err(usb_err)?;
        for ep in [ep_out, ep_in] {
            if let Err(e) = handle.clear_halt(ep) {
                log::debug!("clear_halt({ep:#x}): {e}");
            }
        }
        let product_name = KNOWN_PRODUCT_IDS
            .iter()
            .find(|(p, _)| *p == pid)
            .map(|(_, n)| n.to_string())
            .unwrap_or_else(|| "POD Go / Helix (unknown)".into());
        let info = DeviceInfo { vendor_id: VENDOR_ID, product_id: pid, product_name, interface, ep_out, ep_in };
        log::info!("Device opened: {info}");
        Ok(Self { handle, info, detached_kernel })
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }
}

impl Transport for UsbTransport {
    fn write(&mut self, data: &[u8], timeout_ms: u64) -> Result<usize, TransportError> {
        self.handle.write_bulk(self.info.ep_out, data, Duration::from_millis(timeout_ms.max(1))).map_err(|e| {
            match usb_err(e) {
                TransportError::Usb(m) => TransportError::Usb(format!("bulk write failure: {m}")),
                other => other,
            }
        })
    }

    fn read(&mut self, timeout_ms: u64) -> Result<Vec<u8>, TransportError> {
        let mut buf = vec![0u8; READ_BUFFER];
        let n = self
            .handle
            .read_bulk(self.info.ep_in, &mut buf, Duration::from_millis(timeout_ms.max(1)))
            .map_err(usb_err)?;
        buf.truncate(n);
        Ok(buf)
    }
}

impl Drop for UsbTransport {
    fn drop(&mut self) {
        if let Err(e) = self.handle.release_interface(self.info.interface) {
            log::debug!("release_interface: {e}");
        }
        if self.detached_kernel
            && let Err(e) = self.handle.attach_kernel_driver(self.info.interface)
        {
            log::debug!("attach_kernel_driver: {e}");
        }
        log::info!("Device closed");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// Scripted transport: every read pops the next queued packet.
    #[derive(Default)]
    struct Script {
        reads: VecDeque<Vec<u8>>,
        writes: Vec<Vec<u8>>,
    }

    impl Transport for Script {
        fn write(&mut self, data: &[u8], _t: u64) -> Result<usize, TransportError> {
            self.writes.push(data.to_vec());
            Ok(data.len())
        }
        fn read(&mut self, _t: u64) -> Result<Vec<u8>, TransportError> {
            self.reads.pop_front().ok_or_else(|| TransportError::Timeout("empty".into()))
        }
    }

    /// 16-byte packet from channel `src` → `dst` with command byte `cmd`; `tag` marks it.
    fn pkt(src: u16, dst: u16, cmd: u8, tag: u8) -> Vec<u8> {
        let mut p = vec![0u8; 16];
        p[4..6].copy_from_slice(&src.to_le_bytes());
        p[6..8].copy_from_slice(&dst.to_le_bytes());
        p[11] = cmd;
        p[15] = tag;
        p
    }

    /// Read-channel request (src 0x1001 → dst 0x03EF); its answer mirrors it.
    fn read_request() -> Vec<u8> {
        pkt(0x1001, 0x03EF, 0x04, 0)
    }

    #[test]
    fn is_event_data_checks_channel_and_cmd() {
        assert!(is_event_data(&pkt(0x03F0, 0x1002, 0x04, 0)), "event data frame");
        assert!(!is_event_data(&pkt(0x03F0, 0x1002, 0x10, 0)), "event keepalive answer");
        assert!(!is_event_data(&pkt(0x03F0, 0x1002, 0x08, 0)), "event ack answer");
        assert!(!is_event_data(&pkt(0x03EF, 0x1001, 0x04, 0)), "read channel data");
        assert!(!is_event_data(&pkt(0x03ED, 0x1080, 0x04, 0)), "write channel data");
        assert!(!is_event_data(&[0xF0, 0x03, 0, 0]), "too short");
    }

    #[test]
    fn request_keeps_event_frames_for_the_next_poll() {
        let answer = pkt(0x03EF, 0x1001, 0x04, 9);
        let mut t = EventDemux::new(Script::default());
        t.inner_mut().reads.extend([pkt(0x03F0, 0x1002, 0x04, 1), answer.clone()]);
        assert_eq!(t.request(&read_request(), 100).unwrap(), answer);
        assert_eq!(t.take_kept(), vec![pkt(0x03F0, 0x1002, 0x04, 1)]);
        assert!(t.take_kept().is_empty(), "taken once");
    }

    #[test]
    fn keepalive_from_event_channel_is_discarded() {
        let answer = pkt(0x03EF, 0x1001, 0x04, 9);
        let mut t = EventDemux::new(Script::default());
        t.inner_mut().reads.extend([pkt(0x03F0, 0x1002, 0x10, 1), pkt(0x03ED, 0x1080, 0x04, 2), answer.clone()]);
        assert_eq!(t.request(&read_request(), 100).unwrap(), answer);
        t.inner_mut().reads.push_back(pkt(0x03F0, 0x1002, 0x08, 3));
        assert_eq!(t.drain(1), 1);
        assert!(t.take_kept().is_empty(), "keepalive/ack answers and other channels are not kept");
    }

    #[test]
    fn drain_keeps_event_frames_in_arrival_order() {
        let mut t = EventDemux::new(Script::default());
        t.inner_mut().reads.extend([
            pkt(0x03F0, 0x1002, 0x04, 1),
            pkt(0x03EF, 0x1001, 0x10, 2),
            pkt(0x03F0, 0x1002, 0x04, 3),
        ]);
        assert_eq!(t.drain(1), 3);
        assert_eq!(t.take_kept(), vec![pkt(0x03F0, 0x1002, 0x04, 1), pkt(0x03F0, 0x1002, 0x04, 3)]);
    }

    #[test]
    fn clear_kept_drops_pending_frames() {
        let mut t = EventDemux::new(Script::default());
        t.inner_mut().reads.push_back(pkt(0x03F0, 0x1002, 0x04, 1));
        t.drain(1);
        t.clear_kept();
        assert!(t.take_kept().is_empty());
    }
}
