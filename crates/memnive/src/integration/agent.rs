//! Agent identities and capabilities shared by the CLI and Worker.

/// An agent with a managed user integration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Agent {
    /// OpenAI Codex.
    Codex,
    /// Anthropic Claude Code.
    ClaudeCode,
    /// Google Gemini CLI.
    Gemini,
    /// Google Antigravity CLI.
    Agy,
}

impl Agent {
    /// Agents in CLI selection order.
    pub const ALL: [Self; 4] = [Self::Codex, Self::ClaudeCode, Self::Gemini, Self::Agy];

    /// Find an adapter by its stable CLI and catalog ID.
    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.name() == name)
    }

    /// The stable CLI and catalog adapter ID.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude-code",
            Self::Gemini => "gemini",
            Self::Agy => "agy",
        }
    }

    /// The CLI executable name.
    #[cfg(feature = "cli")]
    pub const fn executable(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            _ => self.name(),
        }
    }

    /// The display name shown in setup.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::Gemini => "Gemini CLI",
            Self::Agy => "Antigravity CLI",
        }
    }

    /// The default set of components for a new integration.
    #[cfg(feature = "cli")]
    pub const fn default_components(self) -> &'static str {
        match self {
            Self::Codex | Self::ClaudeCode => "mcp,hook,instructions,skills",
            Self::Gemini => "mcp,hook,instructions",
            Self::Agy => "mcp,hook,skills",
        }
    }

    pub(super) const fn host(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            _ => self.name(),
        }
    }

    pub(super) const fn version(self) -> &'static str {
        match self {
            Self::Codex => "1.3.0",
            Self::ClaudeCode => "2.0.0",
            Self::Gemini => "1.0.0",
            Self::Agy => "1.1.0",
        }
    }

    pub(super) fn supports(self, component: &str) -> bool {
        match component {
            "mcp" | "hook" => true,
            "instructions" => self != Self::Agy,
            "permissions" => self == Self::ClaudeCode,
            "skills" => self != Self::Gemini,
            _ => false,
        }
    }

    pub(super) fn locator(self, component: &str) -> &'static str {
        match (self, component) {
            (Self::Codex, "skills") => "user:.agents/skills",
            (Self::ClaudeCode, "skills") => "user:.claude/skills",
            (Self::Agy, "skills") => "user:.gemini/config/skills",
            (Self::Codex, "instructions") => "user:.codex/AGENTS.md",
            (Self::Codex, _) => "user:.codex/config.toml",
            (Self::ClaudeCode, "mcp") => super::adapters::CLAUDE_MCP,
            (Self::ClaudeCode, "hook" | "permissions") => super::claude_permissions::SETTINGS,
            (Self::ClaudeCode, _) => "user:.claude/CLAUDE.md",
            (Self::Gemini, "mcp" | "hook") => super::json_mcp::GEMINI.locator,
            (Self::Gemini, _) => "user:.gemini/GEMINI.md",
            (Self::Agy, "hook") => super::agy_hooks::LOCATOR,
            (Self::Agy, _) => super::json_mcp::AGY.locator,
        }
    }

    pub(super) fn json_mcp(self) -> Option<&'static super::json_mcp::Config> {
        match self {
            Self::Gemini => Some(&super::json_mcp::GEMINI),
            Self::Agy => Some(&super::json_mcp::AGY),
            _ => None,
        }
    }
}
