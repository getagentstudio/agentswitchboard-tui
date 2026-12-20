use adapter_api::{client_mcp, pty, ws::BoxFuture};
use url::Url;
pub struct RefusingClientMcpConnector;
impl client_mcp::Connector for RefusingClientMcpConnector {
    fn open(
        &self,
        _: Url,
        _: Vec<(String, String)>,
    ) -> BoxFuture<Result<client_mcp::Socket, String>> {
        Box::pin(async { Err("client MCP disabled".into()) })
    }
}
pub struct RefusingPtyConnector;
impl pty::Connector for RefusingPtyConnector {
    fn open(&self, _: Url) -> BoxFuture<Result<pty::Socket, String>> {
        Box::pin(async { Err("remote PTY disabled".into()) })
    }
}
