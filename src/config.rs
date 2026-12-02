use serde::{Deserialize, Serialize};

/// Settings of the package: the Rust form of `config/approvals.php`.
///
/// Read with [`Config::from_app`]. The defaults match the PHP package's defaults. The `models` key is not ported:
/// the four models are concrete types here (see `PORT_BACKLOG.md`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    /// Names of the keys of a diff row.
    pub diff_keys: DiffKeys,
    /// How a creation is held until it is approved.
    pub creation: Creation,
}

/// `diff_keys`.
///
/// Each entry of `modifications.modifications` is a pair of original and modified values, such as
/// `{"ori": "draft", "mod": "active"}`. A row waiting for approval adds `raw` when what a save would store is not exactly
/// `mod`: that is what approving writes. Rename the keys once no row is pending: rows already stored keep the old names,
/// and approving one cannot read them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DiffKeys {
    /// The value before the change. Default `ori`.
    pub original: String,
    /// The value after the change, for reading. Default `mod`.
    pub modified: String,
    /// The value a save stores, when it is not `mod`. Default `raw`.
    pub stored: String,
}

impl Default for DiffKeys {
    fn default() -> Self {
        Self { original: "ori".into(), modified: "mod".into(), stored: "raw".into() }
    }
}

/// `creation`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Creation {
    /// Used by every model that does not choose its own with [`GatesCreation::creation_mode`](crate::GatesCreation).
    pub mode: CreationMode,
    /// The boolean column marking a row as waiting for approval in draft mode. Default `approval_pending`.
    pub draft_column: String,
}

impl Default for Creation {
    fn default() -> Self {
        Self { mode: CreationMode::Deferred, draft_column: "approval_pending".into() }
    }
}

/// How a model implementing [`GatesCreation`](crate::GatesCreation) holds a creation until it is approved.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CreationMode {
    /// Nothing is inserted until the creation is approved. No column needed.
    #[default]
    Deferred,
    /// The row is inserted at once, hidden from queries (see [`not_draft`](crate::not_draft)) until approved, and deleted
    /// if rejected. Needs `draft_column` on the model's table.
    Draft,
}

impl CreationMode {
    /// The `approvals.creation.mode` text: `deferred` or `draft`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deferred => "deferred",
            Self::Draft => "draft",
        }
    }

    /// Read `deferred` or `draft`.
    ///
    /// # Errors
    ///
    /// Any other text is an error, as PHP's `Unknown approval creation mode`.
    pub fn parse(mode: &str) -> crate::Result<Self> {
        match mode {
            "deferred" => Ok(Self::Deferred),
            "draft" => Ok(Self::Draft),
            other => Err(crate::Error::logic(format!("Unknown approval creation mode [{other}]."))),
        }
    }
}

impl Config {
    /// Read the `APPROVALS_*` environment variables over the defaults: `APPROVALS_DIFF_KEY_ORIGINAL`,
    /// `APPROVALS_DIFF_KEY_MODIFIED`, `APPROVALS_DIFF_KEY_STORED`, `APPROVALS_CREATION_MODE` and
    /// `APPROVALS_CREATION_DRAFT_COLUMN`.
    #[must_use]
    pub fn from_env(env: &laravel::config::Env) -> Self {
        let text = |name: &str| env.get::<String>(&format!("APPROVALS_{name}"));
        let mut config = Self::default();

        if let Some(key) = text("DIFF_KEY_ORIGINAL") {
            config.diff_keys.original = key;
        }
        if let Some(key) = text("DIFF_KEY_MODIFIED") {
            config.diff_keys.modified = key;
        }
        if let Some(key) = text("DIFF_KEY_STORED") {
            config.diff_keys.stored = key;
        }
        if let Some(mode) = text("CREATION_MODE").and_then(|mode| CreationMode::parse(&mode).ok()) {
            config.creation.mode = mode;
        }
        if let Some(column) = text("CREATION_DRAFT_COLUMN") {
            config.creation.draft_column = column;
        }

        config
    }

    /// The configuration of the running application, or the defaults outside its context (a plain unit test, a task
    /// spawned with `tokio::spawn`).
    #[must_use]
    pub fn from_app() -> Self {
        if laravel::context::Context::current().is_none() {
            return Self::default();
        }
        laravel::config::config().get::<Self>().cloned().unwrap_or_default()
    }
}
