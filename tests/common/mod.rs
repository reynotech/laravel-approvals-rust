#![allow(dead_code)]
//! Shared MySQL setup: Quay service `tenancy-mysql` (`quay start tenancy-mysql`, 127.0.0.1:33081), database
//! `approvals_rust_test`. Each test runs in a rolled-back transaction on its own numbered copy of that database
//! (`refresh_database`), with the package migrations and the fixture tables.

use std::num::NonZeroU32;
use std::sync::Arc;

use approvals::{Approvable, ApprovalsBuilder, Approver, Dirty, GatesCreation, Options, Policy};
use laravel::foundation::ApplicationBuilder;
use laravel::model::{Changes, Column, Hooks, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Sometimes;
use serde_json::Value;
use spatie_package_tools::Package;

pub const TWO: NonZeroU32 = NonZeroU32::new(2).unwrap();

pub const DATABASE_URL: &str = "mysql://root:secret@127.0.0.1:33081/approvals_rust_test";

/// `APPROVALS_TEST_URL` runs the suite against another server or engine, with that engine's feature enabled.
pub fn database_url() -> String {
    std::env::var("APPROVALS_TEST_URL").unwrap_or_else(|_| DATABASE_URL.to_owned())
}

#[model(hooks, table = "clients")]
pub struct Client {
    pub id: i64,
    pub name: String,
    #[default]
    pub status: String,
    pub billing_address: Option<String>,
    pub rules: Option<Value>,
    pub extra: Option<Value>,
    pub payload: Option<Value>,
    pub notes: Option<String>,
    pub price: Option<laravel::numeric::Decimal>,
    pub blob_value: Option<Vec<u8>>,
    #[default]
    pub approval_pending: bool,
    pub starts_at: Option<laravel::time::civil::DateTime>,
    pub starts_on: Option<laravel::time::civil::Date>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

approvals::hooks!(Client);

impl Approvable for Client {
    fn policy() -> Policy {
        Policy { mergeable: vec!["extra"], no_track_modification: vec!["notes"], ..Policy::default() }
    }

    fn requires_approval_when(&self, dirty: &Dirty) -> bool {
        dirty.has("billing_address")
    }
}

/// What a creation of a `clients` row takes. A field left out is not set, and not part of the request.
macro_rules! input {
    ($input:ident, $model:ident) => {
        #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, laravel::model::Fill)]
        #[fills($model)]
        pub struct $input {
            pub name: String,
            #[serde(
                default,
                skip_serializing_if = "Sometimes::is_missing",
                serialize_with = "approvals::serialize_sometimes"
            )]
            pub status: Sometimes<String>,
            #[serde(
                default,
                skip_serializing_if = "Sometimes::is_missing",
                serialize_with = "approvals::serialize_sometimes"
            )]
            pub billing_address: Sometimes<Option<String>>,
            #[serde(
                default,
                skip_serializing_if = "Sometimes::is_missing",
                serialize_with = "approvals::serialize_sometimes"
            )]
            pub rules: Sometimes<Option<Value>>,
            #[serde(
                default,
                skip_serializing_if = "Sometimes::is_missing",
                serialize_with = "approvals::serialize_sometimes"
            )]
            pub payload: Sometimes<Option<Value>>,
            #[serde(
                default,
                skip_serializing_if = "Sometimes::is_missing",
                serialize_with = "approvals::serialize_sometimes"
            )]
            pub notes: Sometimes<Option<String>>,
        }
    };
}

input!(NewClient, Client);

impl GatesCreation for Client {
    type Input = NewClient;

    fn requires_approval_on_create(input: &NewClient) -> bool {
        input.name.starts_with("gated")
    }

    fn approval_draft_column() -> Option<Column<Self, bool>> {
        Some(Client::approval_pending)
    }
}

/// The same table as `Client`, with another policy each, because the policy belongs to the model type.
macro_rules! variant {
    ($name:ident, $input:ident, $morph:literal, $policy:expr, $mode:expr) => {
        #[model(hooks, table = "clients", morph = $morph)]
        pub struct $name {
            pub id: i64,
            pub name: String,
            #[default]
            pub status: String,
            pub billing_address: Option<String>,
            pub rules: Option<Value>,
            pub extra: Option<Value>,
            pub payload: Option<Value>,
            pub notes: Option<String>,
            pub price: Option<laravel::numeric::Decimal>,
            pub blob_value: Option<Vec<u8>>,
            #[default]
            pub approval_pending: bool,
            pub starts_at: Option<laravel::time::civil::DateTime>,
            pub starts_on: Option<laravel::time::civil::Date>,
            pub created_at: Option<Timestamp>,
            pub updated_at: Option<Timestamp>,
        }

        approvals::hooks!($name);

        impl Approvable for $name {
            fn policy() -> Policy {
                $policy
            }

            fn requires_approval_when(&self, dirty: &Dirty) -> bool {
                dirty.has("billing_address")
            }
        }

        input!($input, $name);

        impl GatesCreation for $name {
            type Input = $input;

            fn requires_approval_on_create(_input: &$input) -> bool {
                true
            }

            fn approval_creation_mode() -> approvals::CreationMode {
                $mode
            }

            fn approval_draft_column() -> Option<Column<Self, bool>> {
                Some($name::approval_pending)
            }
        }
    };
}

variant!(
    NoWrite,
    NewNoWrite,
    "no_write",
    Policy { update_when_approved: false, ..Policy::default() },
    approvals::CreationMode::Deferred
);
variant!(
    DeleteOnApprove,
    NewDeleteOnApprove,
    "delete_on_approve",
    Policy { delete_when_approved: true, ..Policy::default() },
    approvals::CreationMode::Deferred
);
variant!(
    DeleteOnReject,
    NewDeleteOnReject,
    "delete_on_reject",
    Policy { delete_when_disapproved: true, ..Policy::default() },
    approvals::CreationMode::Deferred
);
variant!(Deferred, NewDeferred, "deferred", Policy::default(), approvals::CreationMode::Deferred);
variant!(Draft, NewDraft, "draft", Policy::default(), approvals::CreationMode::Draft);
variant!(
    Quorum,
    NewQuorum,
    "quorum",
    Policy { approvers_required: TWO, disapprovers_required: TWO, ..Policy::default() },
    approvals::CreationMode::Deferred
);

#[model(hooks, table = "reports")]
pub struct Report {
    pub id: i64,
    pub name: String,
    pub rules: Option<String>,
    pub notes: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

// By hand, as a model with hooks of its own does: covers the manual way next to `approvals::hooks!`.
impl Hooks for Report {
    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        approvals::gate(self, changes).await
    }
}

impl Approvable for Report {
    fn policy() -> Policy {
        Policy { approvers_required: TWO, ..Policy::default() }
    }

    fn requires_approval_when(&self, _dirty: &Dirty) -> bool {
        true
    }

    fn approvable_item_groups(&self, _dirty_keys: &[String]) -> Vec<(String, Vec<String>)> {
        vec![("rules".into(), vec!["rules".into()]), ("notes".into(), vec!["notes".into()])]
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, laravel::db::Json)]
pub struct Settings {
    pub theme: String,
    pub notifications: bool,
    pub link: Option<String>,
}

/// Typed JSON columns: a struct, a list and a map.
#[model(hooks, table = "documents")]
pub struct Document {
    pub id: i64,
    pub name: String,
    pub settings: Option<Settings>,
    pub tags: Option<laravel::db::Json<Vec<String>>>,
    pub scores: Option<laravel::db::Json<std::collections::BTreeMap<String, i64>>>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

approvals::hooks!(Document);

impl Approvable for Document {
    fn requires_approval_when(&self, _dirty: &Dirty) -> bool {
        true
    }
}

#[model(table = "reviewers")]
pub struct Reviewer {
    pub id: i64,
    pub name: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl Approver for Reviewer {
    fn authorized_to_approve(&self, _modification: &approvals::Modification) -> bool {
        true
    }

    fn authorized_to_disapprove(&self, _modification: &approvals::Modification) -> bool {
        true
    }
}

/// Never authorized to approve, always allowed to disapprove.
#[model(table = "reviewers", morph = "guest")]
pub struct Guest {
    pub id: i64,
    pub name: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl Approver for Guest {
    fn authorized_to_disapprove(&self, _modification: &approvals::Modification) -> bool {
        true
    }
}

/// An input from its JSON, as a request would arrive.
pub fn input<I: serde::de::DeserializeOwned>(value: Value) -> I {
    serde_json::from_value(value).expect("an input")
}

#[cfg(feature = "schemaless")]
mod profile {
    use super::*;

    #[model(hooks, table = "profiles")]
    pub struct Profile {
        pub id: i64,
        pub name: String,
        pub extra: approvals::schemaless::Schemaless,
        pub created_at: Option<Timestamp>,
        pub updated_at: Option<Timestamp>,
    }

    approvals::hooks!(Profile);

    impl Approvable for Profile {
        fn policy() -> Policy {
            Policy { mergeable: vec!["extra"], ..Policy::default() }
        }

        fn requires_approval_when(&self, dirty: &Dirty) -> bool {
            dirty.has("extra")
        }
    }
}

#[cfg(feature = "schemaless")]
pub use profile::Profile;

/// The tables of the test models.
pub fn fixtures() -> Package {
    Package::new("fixtures").migrations(fixture_migrations())
}

pub fn configure() -> ApplicationBuilder {
    configure_with(|builder| builder, true)
}

/// [`configure`] with more models in the builder, and with or without the media library's provider.
pub fn configure_with(extra: impl FnOnce(ApprovalsBuilder) -> ApprovalsBuilder, media: bool) -> ApplicationBuilder {
    #[cfg(not(feature = "media"))]
    let _ = media;

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", database_url())
        .with_envs([("MEDIA_DISK", "public"), ("QUEUE_CONVERSIONS_BY_DEFAULT", "false")])
        .with_config(|config, _| {
            use laravel::config::filesystems::LocalDisk;
            config.filesystems.add_disk("public", LocalDisk::new("storage/media").public().mount("/media"));
        })
        .with_providers(|providers| {
            let builder = ApprovalsBuilder::new()
                .gating_model::<Client>()
                .gating_model::<NoWrite>()
                .gating_model::<DeleteOnApprove>()
                .gating_model::<DeleteOnReject>()
                .gating_model::<Deferred>()
                .gating_model::<Draft>()
                .gating_model::<Quorum>()
                .model::<Report>()
                .model::<Document>();
            #[cfg(feature = "schemaless")]
            let builder = builder.model::<Profile>();
            providers.add(extra(builder).provider());
            #[cfg(feature = "media")]
            if media {
                providers.add(approvals::medialibrary::service_provider());
            }
            providers.add(fixtures());
        })
        .refresh_database()
}

pub fn create() -> Application {
    configure().create()
}

/// Options that hold every save of the scope.
pub fn gate_all() -> Options {
    Options { requires_approval: Some(Arc::new(|_| true)), ..Options::default() }
}

/// [`NextSave`] with only its meta.
pub fn meta(value: Value) -> approvals::NextSave {
    approvals::NextSave { meta: Some(value), ..Default::default() }
}

laravel::db::migrations!(fn fixture_migrations = "tests/migrations");
