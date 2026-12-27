use agentstudio_gateway_core::ports::central_transport::{
    CentralSocketError, CentralTextSocket, CentralTransportError, CentralUpgradeResponse,
    CentralWebSocketTransport, DialStageSlot, TransportDialStage,
};
#[cfg(feature = "staged-authority")]
use agentstudio_gateway_core::remote::person_link_settings::{
    CredentialAcquisitionError, CredentialFuture, PersonLinkSettingError, PersonUpgradeCredential,
    PersonUpgradeCredentialProvider, UpgradeAttemptOutcome,
};
use futures_util::{SinkExt, StreamExt, future::BoxFuture};
use hyper::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use tokio_tungstenite::{
    Connector, MaybeTlsStream,
    tungstenite::{Error, Message, client::IntoClientRequest, error::ProtocolError},
};
use zeroize::Zeroizing;
pub trait TlsConnectorFactory: Send + Sync + 'static {
    fn connector(&self) -> Result<Connector, CentralTransportError>;
}
pub struct PlatformTlsConnectorFactory;
impl TlsConnectorFactory for PlatformTlsConnectorFactory {
    fn connector(&self) -> Result<Connector, CentralTransportError> {
        crate::remote::central_tls::central_tls_connector()
            .map_err(|_| CentralTransportError::RequestRefused)
    }
}
pub struct TungsteniteCentralTransport(pub Box<dyn TlsConnectorFactory>);
struct DesktopSocket(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
);
impl CentralTextSocket for DesktopSocket {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        Box::pin(async move {
            self.0
                .send(Message::text(text))
                .await
                .map_err(|_| CentralSocketError::Transport)
        })
    }
    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>> {
        Box::pin(async move {
            loop {
                match self.0.next().await {
                    None | Some(Ok(Message::Close(_))) => return Err(CentralSocketError::Closed),
                    Some(Err(_)) => return Err(CentralSocketError::Transport),
                    Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
                    Some(Ok(_)) => continue,
                }
            }
        })
    }
}
fn sensitive_protocol(bytes: &[u8]) -> Result<HeaderValue, CentralTransportError> {
    let mut value =
        HeaderValue::from_bytes(bytes).map_err(|_| CentralTransportError::RequestRefused)?;
    value.set_sensitive(true);
    Ok(value)
}
impl CentralWebSocketTransport for TungsteniteCentralTransport {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        protocol: Zeroizing<Vec<u8>>,
        stage: &'a DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>> {
        Box::pin(async move {
            let mut request = url
                .into_client_request()
                .map_err(|_| CentralTransportError::RequestRefused)?;
            request
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, sensitive_protocol(&protocol)?);
            let uri = request.uri();
            let is_tls = match uri.scheme_str() {
                Some("wss") => true,
                Some("ws") => false,
                _ => return Err(CentralTransportError::RequestRefused),
            };
            let host = uri
                .host()
                .ok_or(CentralTransportError::RequestRefused)?
                .trim_matches(['[', ']']);
            let port = uri.port_u16().unwrap_or(if is_tls { 443 } else { 80 });
            // Resolve trust and identity before any DNS or TCP work.
            let tls = if is_tls {
                let Connector::Rustls(config) = self.0.connector()? else {
                    return Err(CentralTransportError::RequestRefused);
                };
                let name = rustls::pki_types::ServerName::try_from(host.to_owned())
                    .map_err(|_| CentralTransportError::RequestRefused)?;
                Some((tokio_rustls::TlsConnector::from(config), name))
            } else {
                None
            };

            stage.record_transport_stage(TransportDialStage::DnsResolve);
            let addrs: Vec<_> = tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| CentralTransportError::Unreachable)?
                .collect();
            if addrs.is_empty() {
                return Err(CentralTransportError::Unreachable);
            }
            stage.record_transport_stage(TransportDialStage::TcpConnect);
            let mut connected = None;
            for address in addrs {
                if let Ok(stream) = tokio::net::TcpStream::connect(address).await {
                    connected = Some(stream);
                    break;
                }
            }
            let tcp = connected.ok_or(CentralTransportError::Unreachable)?;
            let stream = if let Some((connector, name)) = tls {
                stage.record_transport_stage(TransportDialStage::TlsHandshake);
                MaybeTlsStream::Rustls(
                    connector
                        .connect(name, tcp)
                        .await
                        .map_err(|_| CentralTransportError::Unreachable)?,
                )
            } else {
                MaybeTlsStream::Plain(tcp)
            };
            stage.record_transport_stage(TransportDialStage::WebSocketUpgrade);
            let (socket, response) =
                tokio_tungstenite::client_async_with_config(request, stream, None)
                    .await
                    .map_err(|error| match error {
                        Error::Http(response) => {
                            CentralTransportError::HttpStatus(response.status().as_u16())
                        }
                        Error::Protocol(ProtocolError::SecWebSocketSubProtocolError(_)) => {
                            CentralTransportError::SubprotocolProtocolError
                        }
                        _ => CentralTransportError::Unreachable,
                    })?;
            Ok(CentralUpgradeResponse {
                status_code: response.status().as_u16(),
                subprotocol_headers: response
                    .headers()
                    .get_all(SEC_WEBSOCKET_PROTOCOL)
                    .iter()
                    .map(|v| v.as_bytes().to_vec())
                    .collect(),
                socket: Box::new(DesktopSocket(socket)),
            })
        })
    }
}
pub fn desktop_client<
    T: agentstudio_gateway_core::ports::central_endpoint::CentralEndpointTarget,
>(
    settings: agentstudio_gateway_core::remote::person_link_settings::PersonLinkSettings<T>,
    clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
) -> agentstudio_gateway_core::remote::central_person_link::CentralPersonLinkClient<T> {
    use std::sync::Arc;
    agentstudio_gateway_core::remote::central_person_link::CentralPersonLinkClient::new(
        settings,
        clock,
        Arc::new(TungsteniteCentralTransport(Box::new(
            PlatformTlsConnectorFactory,
        ))),
        Arc::new(crate::desktop_clock::UuidV7CorrelationIssuer),
    )
}
#[cfg(feature = "staged-authority")]
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct StagedLoopbackPersonLinkUrl {
    text: String,
    organization: fleet_identity_protocol::OrganizationId,
}
#[cfg(feature = "staged-authority")]
impl StagedLoopbackPersonLinkUrl {
    pub fn parse(text: &str) -> Result<Self, PersonLinkSettingError> {
        use agentstudio_gateway_core::remote::person_link_settings::PersonLinkUrl as SecureUrl;
        let checked = if let Some(rest) = text.strip_prefix("ws://") {
            let uri = text
                .parse::<hyper::Uri>()
                .map_err(|_| PersonLinkSettingError::UrlNotPersonLink)?;
            if !uri.host().is_some_and(|h| {
                h.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            }) {
                return Err(PersonLinkSettingError::UrlNotPersonLink);
            }
            SecureUrl::parse(&format!("wss://{rest}"))?
        } else {
            SecureUrl::parse(text)?
        };
        Ok(Self {
            text: text.into(),
            organization: checked.organization().clone(),
        })
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
    pub fn organization(&self) -> &fleet_identity_protocol::OrganizationId {
        &self.organization
    }
}
#[cfg(feature = "staged-authority")]
impl agentstudio_gateway_core::ports::central_endpoint::CentralEndpointTarget
    for StagedLoopbackPersonLinkUrl
{
    fn as_str(&self) -> &str {
        self.as_str()
    }
    fn organization(&self) -> &fleet_identity_protocol::OrganizationId {
        self.organization()
    }
}
#[cfg(feature = "staged-authority")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedSessionRoutes {
    pub scope: agentstudio_gateway_core::session::gateway_scope::GatewayScope,
    pub session_endpoints: std::collections::BTreeMap<String, String>,
}
#[cfg(feature = "staged-authority")]
impl agentstudio_gateway_core::session::gateway_scope::SessionEndpointResolver
    for StagedSessionRoutes
{
    fn endpoint_for(
        &self,
        summary: &central_link_protocol::person_link_rpc::PersonSessionSummary,
        scoped_machine_id: &workspace_ids::MachineId,
    ) -> Option<agentstudio_gateway_contract::session_contract::EndpointRef> {
        use agentstudio_gateway_core::session::gateway_scope::{GatewayScope, SessionRoutes};
        use central_link_protocol::person_link_rpc::PersonSessionState;
        if &summary.read_address.machine_id != scoped_machine_id
            || summary.session_state == PersonSessionState::Detached
        {
            return None;
        }
        if let GatewayScope::Machine {
            service_id,
            endpoints,
            ..
        } = &self.scope
            && let Some(id) = self
                .session_endpoints
                .get(summary.read_address.session_id.as_str())
            && endpoints.contains(id)
        {
            return Some(
                agentstudio_gateway_contract::session_contract::EndpointRef {
                    service_id: service_id.clone(),
                    endpoint_id: id.clone(),
                },
            );
        }
        SessionRoutes {
            scope: self.scope.clone(),
        }
        .endpoint_for(summary, scoped_machine_id)
    }

    fn endpoint_for_session_id(
        &self,
        id: &str,
    ) -> Option<agentstudio_gateway_contract::session_contract::EndpointRef> {
        use agentstudio_gateway_core::session::gateway_scope::{GatewayScope, SessionRoutes};
        if let GatewayScope::Machine { service_id, .. } = &self.scope {
            return Some(
                agentstudio_gateway_contract::session_contract::EndpointRef {
                    service_id: service_id.clone(),
                    endpoint_id: self.session_endpoints.get(id)?.clone(),
                },
            );
        }
        SessionRoutes {
            scope: self.scope.clone(),
        }
        .endpoint_for_session_id(id)
    }

    fn directory(
        &self,
        local: &workspace_ids::MachineId,
    ) -> Vec<(
        workspace_ids::MachineId,
        Vec<agentstudio_gateway_contract::session_contract::EndpointRef>,
    )> {
        agentstudio_gateway_core::session::gateway_scope::SessionRoutes {
            scope: self.scope.clone(),
        }
        .directory(local)
    }
    fn serves_machine(&self, machine_id: &workspace_ids::MachineId) -> bool {
        agentstudio_gateway_core::session::gateway_scope::SessionRoutes {
            scope: self.scope.clone(),
        }
        .serves_machine(machine_id)
    }
}
#[cfg(feature = "staged-authority")]
pub struct SingleUseConfigBearerProvider(
    pub Option<PersonUpgradeCredential<StagedLoopbackPersonLinkUrl>>,
);
#[cfg(feature = "staged-authority")]
impl PersonUpgradeCredentialProvider<StagedLoopbackPersonLinkUrl>
    for SingleUseConfigBearerProvider
{
    fn acquire<'a>(
        &'a mut self,
        _: &'a StagedLoopbackPersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a, StagedLoopbackPersonLinkUrl> {
        Box::pin(async {
            self.0
                .take()
                .ok_or(CredentialAcquisitionError::WaitingForFreshCredential)
        })
    }
    fn configured_digest(&self) -> Option<[u8; 64]> {
        self.0.as_ref().map(|cred| cred.digest())
    }
}

#[cfg(test)]
#[path = "desktop_central_transport_test.rs"]
mod tests;
