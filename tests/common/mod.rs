#![allow(dead_code)]
//! Shared MySQL setup: Quay service `tenancy-mysql` (`quay start tenancy-mysql`, 127.0.0.1:33081), database
//! `approvals_rust_test`. Each test runs in a rolled-back transaction on its own numbered copy of that database
//! (`refresh_database`), with the package migrations and the fixture tables.

use std::sync::Arc;

use approvals::{Approvable, Approver, ApprovalsBuilder, Dirty, GatesCreation, Options, Policy};
use laravel::foundation::ApplicationBuilder;
use laravel::model::{Changes, Hooks, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::Value;
use spatie_package_tools::Package;

pub const DATABASE_URL: &str = "mysql://root:secret@127.0.0.1:33081/approvals_rust_test";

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

impl GatesCreation for Client {
    fn requires_approval_on_create(attributes: &approvals::Attributes) -> bool {
        attributes.get("name").and_then(Value::as_str).is_some_and(|name| name.starts_with("gated"))
    }
}

/// The same table as `Client`, with another policy each, because the policy belongs to the model type.
macro_rules! variant {
    ($name:ident, $morph:literal, $policy:expr, $mode:expr) => {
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

        impl GatesCreation for $name {
            fn requires_approval_on_create(_attributes: &approvals::Attributes) -> bool {
                true
            }

            fn approval_creation_mode() -> approvals::CreationMode {
                $mode
            }
        }
    };
}

variant!(NoWrite, "no_write", Policy { update_when_approved: false, ..Policy::default() }, approvals::CreationMode::Deferred);
variant!(DeleteOnApprove, "delete_on_approve", Policy { delete_when_approved: true, ..Policy::default() }, approvals::CreationMode::Deferred);
variant!(DeleteOnReject, "delete_on_reject", Policy { delete_when_disapproved: true, ..Policy::default() }, approvals::CreationMode::Deferred);
variant!(Deferred, "deferred", Policy::default(), approvals::CreationMode::Deferred);
variant!(Draft, "draft", Policy::default(), approvals::CreationMode::Draft);
variant!(Quorum, "quorum", Policy { approvers_required: 2, disapprovers_required: 2, ..Policy::default() }, approvals::CreationMode::Deferred);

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
        Policy { approvers_required: 2, ..Policy::default() }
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

impl Approver for Reviewer {}

/// Never authorized to approve, always allowed to disapprove.
#[model(table = "reviewers", morph = "guest")]
pub struct Guest {
    pub id: i64,
    pub name: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl Approver for Guest {
    fn authorized_to_approve(&self, _modification: &approvals::Modification) -> bool {
        false
    }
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

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", DATABASE_URL)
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
            providers.add(builder.provider());
            #[cfg(feature = "media")]
            providers.add(approvals::medialibrary::service_provider());
            providers.add(Package::new("fixtures").migrations(laravel::db::migrations!("tests/migrations")));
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
