//! Exposes the Cursor protocol adapter, peripheral services, and thin transport.

pub(crate) mod destination;
pub mod protocol;
pub mod services;
pub mod switch;
pub mod transport;

pub use transport::{TransportHandle, TransportRegistry, TransportRoute};
