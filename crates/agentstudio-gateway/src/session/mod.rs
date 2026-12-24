pub use agentstudio_gateway_core::session::{
    around_window, command_requests, copy_cache, gateway_meter, message_assembler, page_service,
    router_item_view, session_source, session_workspace_ext,
};
pub mod gateway_scope {
    #[cfg(feature = "staged-authority")]
    pub use crate::desktop_central_transport::StagedSessionRoutes as SessionRoutes;
    #[cfg(not(feature = "staged-authority"))]
    pub use agentstudio_gateway_core::session::gateway_scope::SessionRoutes;
    pub use agentstudio_gateway_core::session::gateway_scope::{
        GatewayScope, MachineScope, SessionEndpointResolver,
    };
}
