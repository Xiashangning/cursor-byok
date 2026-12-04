//! Builds the top-level server router.

use crate::{
    control::AccessToken, cursor::transport::TransportRegistry, network::NetworkClients, Result,
};

pub fn router(
    registry: TransportRegistry,
    clients: NetworkClients,
    access_token: AccessToken,
) -> Result<axum::Router> {
    super::cursor::router(registry, clients, access_token)
}
