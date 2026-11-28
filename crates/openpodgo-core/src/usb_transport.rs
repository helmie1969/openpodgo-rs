//! USB bulk transport layer for the POD Go vendor interface.
//!
//! Implements device opening, vendor-specific interface claim, and the bulk
//! write/read helpers with the strict request→response pattern and the
//! "stale data drain" described in <https://github.com/allansomensi/openhx>.
//!
//! The [`Transport`] trait abstracts the wire so sessions and the device API
//! can be tested offline with a scripted mock.

use std::time::{Duration, Instant};

use rusb::{Direction, TransferType, UsbContext};

/// Line 6 Vendor ID.
pub const VENDOR_ID: u16 = 0x0E41;

/// Known PIDs of the Helix/HX family (reference). The POD Go PID is
/// autodetected: any Line 6 device exposing a vendor-specific interface with a
/// pair of bulk endpoints is a candidate.
pub const KNOWN_PRODUCT_IDS: &[(u16, &str)] = &[
    (0x4247, "POD Go"),
    (0x4246, "HX Stomp"),
    (0x4253, "HX Stomp XL"),
    (0x5055, "HX Stomp (alt)"),
];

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
        let mut drained = 0;
        while self.read(timeout_ms).is_ok() {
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

    /// CHANNEL-FILTERED request→response.
    ///
    /// The IN EP is shared by the logical channels (read 0x03EF, write 0x03ED,
    /// events 0x03F0) and the device pushes unsolicited packets. The
    /// legitimate response mirrors the request's src/dst:
    /// `IN[4:8] == OUT[6:8] + OUT[4:6]`. Packets from other channels are
    /// discarded until it is found or the timeout expires.
    fn request(&mut self, data: &[u8], timeout_ms: u64) -> Result<Vec<u8>, TransportError> {
        let expected: Option<[u8; 4]> =
            (data.len() >= 8).then(|| [data[6], data[7], data[4], data[5]]);
        self.write(data, timeout_ms)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now()).as_millis().max(1) as u64;
            let resp = self.read(remaining)?;
            match expected {
                None => return Ok(resp),
                Some(_) if resp.len() < 8 => return Ok(resp),
                Some(exp) if resp[4..8] == exp => return Ok(resp),
                Some(exp) => {
                    log::debug!(
                        "request: discarded packet from channel {:02x?} (expected {:02x?})",
                        &resp[4..8],
                        exp
                    );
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
        self.handle
            .write_bulk(self.info.ep_out, data, Duration::from_millis(timeout_ms.max(1)))
            .map_err(|e| match usb_err(e) {
                TransportError::Usb(m) => TransportError::Usb(format!("bulk write failure: {m}")),
                other => other,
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
