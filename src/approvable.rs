use laravel::model::Model;
use serde_json::{Map, Value as Json};

use crate::{Config, CreationMode};

/// The settings of a model that goes through approvals: the PHP trait's `$approversRequired`, `$updateWhenApproved`,
/// `$noTrackModification` and the other properties and overridable methods that do not need an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Approvers needed to approve a change. Default 1.
    pub approvers_required: i32,
    /// Disapprovers needed to reject a change. Default 1.
    pub disapprovers_required: i32,
    /// Whether approving writes the change to the model, or only marks it as approved. A creation is always written.
    pub update_when_approved: bool,
    /// Whether approving deletes the [`Modification`](crate::Modification) instead of marking it as approved.
    pub delete_when_approved: bool,
    /// Whether rejecting deletes the [`Modification`](crate::Modification) instead of marking it as rejected.
    pub delete_when_disapproved: bool,
    /// Columns that are not recorded in the audit row of a direct save (`$noTrackModification`). They still travel in a
    /// held change, so approving it does not lose them, and they do not hold a save back on their own.
    pub no_track_modification: Vec<&'static str>,
    /// JSON columns merged key by key on approval, the way PHP merges an attribute exposing `set($key, $value)`
    /// (`spatie/laravel-schemaless-attributes`). The diff keeps only the sub-keys that changed. Every other column is
    /// kept and written whole.
    pub mergeable: Vec<&'static str>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            approvers_required: 1,
            disapprovers_required: 1,
            update_when_approved: true,
            delete_when_approved: false,
            delete_when_disapproved: false,
            no_track_modification: Vec::new(),
            mergeable: Vec::new(),
        }
    }
}

/// A model whose changes can be captured as a pending [`Modification`](crate::Modification) instead of being saved
/// directly: the Rust form of the PHP `RequiresApprovalWhenChanges` trait and the `Approvable` contract.
///
/// Implement it on the model, register the model with [`Approvals::register`](crate::Approvals::register), and call
/// [`gate`](crate::gate) from the model's `Hooks::updating`:
///
/// ```ignore
/// #[model(hooks)]
/// pub struct Client { pub id: i64, pub name: String, pub billing_address: Option<String> }
///
/// impl Approvable for Client {
///     fn requires_approval_when(&self, dirty: &Dirty) -> bool {
///         dirty.has("billing_address")
///     }
/// }
///
/// impl Hooks for Client {
///     async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
///         approvals::gate(self, changes).await
///     }
/// }
/// ```
pub trait Approvable: Model {
    /// The settings of this model. Default: one approver, one disapprover, write on approval.
    fn policy() -> Policy {
        Policy::default()
    }

    /// Decides when an update needs approval instead of being saved (`requiresApprovalWhenTrait`). Default: never.
    fn requires_approval_when(&self, _dirty: &Dirty) -> bool {
        false
    }

    /// Opt in to per-group decisions (`approvableItemGroups`): the field groups that are decided independently, such as
    /// `[("rules", vec!["rules"]), ("notes", vec!["notes"])]`. Changed keys not covered by any group stay together in one
    /// more item, [`ModificationItem::KEY_UNGROUPED`](crate::ModificationItem::KEY_UNGROUPED). Default: no items, the
    /// change is decided as a whole.
    fn approvable_item_groups(&self, _dirty_keys: &[String]) -> Vec<(String, Vec<String>)> {
        Vec::new()
    }
}

/// A model whose creation can need approval (the `GatesCreation` contract).
///
/// laravel-rust inserts a row as soon as `create!` runs, so a creation is gated by sending it through
/// [`create`](crate::create) with its attributes instead.
pub trait GatesCreation: Approvable {
    /// Whether creating a model with these attributes needs approval.
    fn requires_approval_on_create(attributes: &Attributes) -> bool;

    /// How a creation is held until it is approved. Default: `approvals.creation.mode`. A model leaving draft mode
    /// stops hiding its rows, so approve those first.
    fn approval_creation_mode() -> CreationMode {
        Config::from_app().creation.mode
    }

    /// The boolean column marking a row as waiting for approval in draft mode. Default: `approvals.creation.draft_column`.
    fn approval_draft_column() -> String {
        Config::from_app().creation.draft_column
    }
}

/// The attributes of a row about to be created, by column.
pub type Attributes = Map<String, Json>;

/// The columns an update changes, with the value each had before and the value it will have: the argument of
/// [`Approvable::requires_approval_when`]. Values are the JSON the diff keeps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dirty(pub(crate) Vec<(String, Json, Json)>);

impl Dirty {
    /// Whether `column` changes.
    #[must_use]
    pub fn has(&self, column: &str) -> bool {
        self.0.iter().any(|(name, ..)| name == column)
    }

    /// The names of the changed columns, in field order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(name, ..)| name.as_str())
    }

    /// The value `column` has before the update.
    #[must_use]
    pub fn original(&self, column: &str) -> Option<&Json> {
        self.0.iter().find(|(name, ..)| name == column).map(|(_, old, _)| old)
    }

    /// The value `column` will have.
    #[must_use]
    pub fn modified(&self, column: &str) -> Option<&Json> {
        self.0.iter().find(|(name, ..)| name == column).map(|(.., new)| new)
    }

    /// Whether nothing changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
