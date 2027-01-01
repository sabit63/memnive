//! Suggested server commands for status reports. Never execute these on the client.
#[derive(Clone, Copy)]
pub enum Kind<'a> {
    Llm(&'a str),
    Vector(&'a str),
}

impl std::fmt::Display for Kind<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Llm(stage) => write!(f, "llm stage={stage}"),
            Self::Vector(subject) => write!(f, "vector subject={subject}"),
        }
    }
}

impl<'a> Kind<'a> {
    /// Decode a validated system.work row.
    pub fn from_item(item: &'a serde_json::Value) -> Self {
        if item["kind"] == "llm" {
            Self::Llm(item["stage"].as_str().expect("validated stage"))
        } else {
            Self::Vector(item["subject"].as_str().expect("validated subject"))
        }
    }

    pub fn capability(self) -> &'static str {
        match self {
            Self::Llm(_) => "generation",
            Self::Vector(_) => "vector",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ReadScope<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

impl<'a> ReadScope<'a> {
    fn argument(self) -> &'a str {
        // The CLI resolves IDs before names.
        if self.name.contains(char::is_control) || uuid::Uuid::try_parse(self.name).is_ok() {
            self.id
        } else {
            self.name
        }
    }
}

#[derive(Clone, Copy)]
pub enum Issue<'a> {
    Permission {
        scope: ReadScope<'a>,
        kind: Kind<'a>,
    },
    SavedFailure {
        scope: ReadScope<'a>,
        kind: Kind<'a>,
    },
    Reason(&'a str, Option<&'a str>),
}

impl<'a> Issue<'a> {
    pub fn blocked(
        scope: ReadScope<'a>,
        kind: Kind<'a>,
        code: &'a str,
        failed: Option<u64>,
        denied_vector: Option<Kind<'a>>,
    ) -> Self {
        if failed.is_some() {
            Self::SavedFailure { scope, kind }
        } else if let ("EMBEDDING_REQUIRED", Some(kind)) = (code, denied_vector) {
            Self::Permission { scope, kind }
        } else {
            Self::Reason(code, Some(kind.capability()))
        }
    }
}

pub fn command(issue: Issue<'_>) -> Option<String> {
    let quote = |scope: &str| format!("'{}'", scope.replace('\'', "'\\''"));
    Some(match issue {
        Issue::Permission { scope, kind } => {
            let scope = scope.argument();
            let flag = match kind {
                Kind::Llm(_) => "--allow-generation",
                Kind::Vector(_) => "--allow-embedding",
            };
            if scope.starts_with('-') {
                format!("memnive admin scope update {flag} true -- {}", quote(scope))
            } else {
                format!("memnive admin scope update {} {flag} true", quote(scope))
            }
        }
        Issue::SavedFailure {
            scope,
            kind: Kind::Llm(stage),
        } => {
            let scope = scope.argument();
            let separator = if scope.starts_with('-') { "=" } else { " " };
            format!(
                "memnive admin work retry --kind llm --scope{separator}{} --stage {stage}",
                quote(scope)
            )
        }
        Issue::SavedFailure {
            kind: Kind::Vector(_),
            ..
        } => "memnive admin work retry --kind vector --selected".into(),
        Issue::Reason(code, capability) => match (code, capability) {
            ("PROVIDER_UNAVAILABLE", Some("generation")) => {
                "memnive provider select --generation=<provider-id>".into()
            }
            ("PROVIDER_UNAVAILABLE", Some("vector")) | ("EMBEDDING_REQUIRED", _) => {
                "memnive provider select --vector=<provider-id>".into()
            }
            ("PROVIDER_UNAVAILABLE" | "MODEL_UNAVAILABLE", _) => "memnive provider ls".into(),
            ("CREDENTIAL_MISSING" | "AUTHENTICATION_FAILED", _) => {
                "memnive provider test -- <provider-id>".into()
            }
            _ => return None,
        },
    })
}
