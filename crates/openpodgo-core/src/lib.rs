//! # openpodgo-core
//!
//! Open-source library for the **Line 6 POD Go** on Linux: the USB vendor
//! protocol of the Helix/HX family (bulk transfers + presets in MessagePack),
//! reverse-engineered by the community (openhx, helix_usb) and adapted to the
//! POD Go (`0e41:4247`). Rust port of the Python `openpodgo` package.
//!
//! Layers (each knows only the one below):
//! [`usb_transport`] → [`packets`] → [`session`] → [`device`].
//! Orthogonal preset decoding: [`preset`], [`l6helix`], [`catalog`], [`editor`].

pub mod catalog;
pub mod device;
pub mod editor;
pub mod error;
pub mod l6helix;
pub mod midi;
pub mod mp;
pub mod notifications;
pub mod packets;
pub mod preset;
pub mod recall;
pub mod res;
pub mod session;
pub mod usb_transport;

pub use device::PodGo;
pub use editor::{Io, PresetEditor};
pub use error::{Error, Result};
pub use l6helix::{Block, Preset};
pub use notifications::DeviceEvent;
pub use preset::{ActiveState, PresetEntry};
pub use usb_transport::{DeviceInfo, Transport, TransportError, UsbTransport};
