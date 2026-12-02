use std::sync::Arc;

use laravel::container::Registrar;
use laravel::event::Event;
use laravel::model::Updated;
use spatie_package_tools::Package;

use crate::{Approvable, Approvals, Config, GatesCreation, audit_listener};

type Register = Arc<dyn Fn(Approvals) -> Approvals + Send + Sync>;
type Listen = Arc<dyn Fn(&mut Registrar) + Send + Sync>;

/// Registers the package: the configuration, the migrations, the [`Approvals`] registry and the audit listener of each model.
///
/// ```ignore
/// Application::configure().with_providers(|providers| {
///     providers.add(approvals::ApprovalsBuilder::new().model::<Client>().gating_model::<Invoice>().provider());
/// })
/// ```
///
/// Only the models listed here can be decided: a [`Modification`](crate::Modification) records the morph name of its
/// model, and the registry is how a decision finds that model's rows (PHP resolves the class from the morph map).
#[derive(Clone, Default)]
pub struct ApprovalsBuilder {
    registers: Vec<Register>,
    listeners: Vec<Listen>,
}

impl ApprovalsBuilder {
    /// A builder with no models.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a model that goes through approvals, and the listener that audits its direct saves.
    #[must_use]
    pub fn model<M: Approvable>(mut self) -> Self {
        self.registers.push(Arc::new(|approvals| approvals.register::<M>()));
        self.listeners.push(Arc::new(|app: &mut Registrar| {
            app.events().listen_at_dispatch(async |event: Event<Updated<M>>| audit_listener::<M>(&event).await);
        }));
        self
    }

    /// Register a model whose creation can need approval, and the listener that audits its direct saves.
    #[must_use]
    pub fn gating_model<M: GatesCreation>(mut self) -> Self {
        self.registers.push(Arc::new(|approvals| approvals.register_gating::<M>()));
        self.listeners.push(Arc::new(|app: &mut Registrar| {
            app.events().listen_at_dispatch(async |event: Event<Updated<M>>| audit_listener::<M>(&event).await);
        }));
        self
    }

    /// The service provider.
    ///
    /// It sets the [`Config`] section from the `APPROVALS_*` environment variables (see [`Config::from_env`]) before the
    /// application's own configuration, which can override any field with
    /// `with_config(|config, _| config.section_mut::<Config>().creation.mode = CreationMode::Draft)`.
    #[must_use]
    pub fn provider(self) -> Package {
        let registers = self.registers;
        let listeners = self.listeners;

        Package::new("approvals")
            .config(|config, env| {
                config.set(Config::from_env(env));
            })
            .migrations(laravel::db::migrations!("database/migrations"))
            .register(move |app| {
                let registers = registers.clone();
                app.singleton(move |_app| {
                    let registers = registers.clone();
                    async move { Ok(registers.iter().fold(Approvals::new(), |approvals, register| register(approvals))) }
                });

                for listen in &listeners {
                    listen(app);
                }
            })
    }
}

/// The service provider with no models registered: add them with [`ApprovalsBuilder`].
#[must_use]
pub fn service_provider() -> Package {
    ApprovalsBuilder::new().provider()
}
