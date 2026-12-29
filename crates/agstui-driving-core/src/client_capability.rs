/// The source of a served answer is the operation that reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    LocalUi,
    SessionDirectory,
    SessionCommands,
    AgentCatalog,
    Requests,
    FolderSelection,
    Editor,
    PluginList,
    Projects,
    ToolServers,
    ToolResources,
    References,
    Integrations,
    Shell,
    Usage,
    Diff,
    Export,
    Worktrees,
    Automations,
    ProviderConnection,
    Rewind,
    SideChat,
    PluginManagement,
    Pairing,
    Web,
    Reload,
    RemoteTerminal,
    Unknown,
}

#[derive(Debug)]
pub enum Answer<T> {
    Served(T),
    ProtocolFact(&'static str, T),
    NotServed(Capability),
}

impl Capability {
    pub fn declaration(self) -> Answer<Self> {
        use Capability as C;
        match self {
            C::LocalUi
            | C::SessionDirectory
            | C::SessionCommands
            | C::AgentCatalog
            | C::Requests
            | C::FolderSelection
            | C::Editor
            | C::Projects
            | C::PluginList => Answer::Served(self),
            C::Pairing | C::Web | C::Reload => Answer::NotServed(self), // Permanently removed by owner, D229/D231.
            C::ToolServers
            | C::ToolResources
            | C::References
            | C::Integrations
            | C::Shell
            | C::Usage
            | C::Diff
            | C::Export
            | C::Worktrees
            | C::Automations
            | C::ProviderConnection
            | C::Rewind
            | C::SideChat
            | C::PluginManagement
            | C::RemoteTerminal
            | C::Unknown => Answer::NotServed(self),
        }
    }
}
