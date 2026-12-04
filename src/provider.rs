use std::sync::{Arc, Mutex, PoisonError};

use laravel::container::Registrar;
use laravel::event::Event;
use laravel::model::Updated;
use spatie_package_tools::Package;

use crate::{Approvable, Approvals, Config, CreationMode, Error, GatesCreation, audit_listener};

type Register = Arc<dyn Fn(Approvals) -> crate::Result<Approvals> + Send + Sync>;
type Listen = Arc<dyn Fn(&mut Registrar) + Send + Sync>;

#[derive(Clone)]
struct Registration {
    morph: &'static str,
    register: Register,
    listen: Listen,
}

fn listen<M: Approvable>() -> Listen {
    Arc::new(|app: &mut Registrar| {
        app.events().listen_at_dispatch(async |event: Event<Updated<M>>| audit_listener::<M>(&event).await);
    })
}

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
    models: Vec<Registration>,
    /// Morph names registered more than once.
    duplicates: Vec<&'static str>,
}

impl ApprovalsBuilder {
    /// A builder with no models.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a model that goes through approvals, and the listener that audits its direct saves.
    #[must_use]
    pub fn model<M: Approvable>(self) -> Self {
        self.add(Registration {
            morph: M::META.morph,
            register: Arc::new(Approvals::register::<M>),
            listen: listen::<M>(),
        })
    }

    /// Register a model whose creation can need approval, and the listener that audits its direct saves. Use it instead of
    /// [`model`](Self::model), not next to it.
    #[must_use]
    pub fn gating_model<M: GatesCreation>(self) -> Self {
        self.add(Registration {
            morph: M::META.morph,
            register: Arc::new(Approvals::register_gating::<M>),
            listen: listen::<M>(),
        })
    }

    /// A second registration under a morph name is kept as a problem for the boot to report.
    fn add(mut self, registration: Registration) -> Self {
        if self.models.iter().any(|known| known.morph == registration.morph) {
            self.duplicates.push(registration.morph);
        } else {
            self.models.push(registration);
        }

        self
    }

    /// The service provider.
    ///
    /// It sets the [`Config`] section from the `APPROVALS_*` environment variables (see [`Config::from_env`]) before the
    /// application's own configuration, which can override any field with
    /// `with_config(|config, _| config.section_mut::<Config>().creation.mode = CreationMode::Draft)`.
    ///
    /// The application does not boot with a model registered twice or two models under one morph name, an `APPROVALS_CREATION_MODE` that is neither
    /// `deferred` nor `draft`, or diff keys that are empty or repeated.
    pub fn provider(self) -> Package {
        let ApprovalsBuilder { models, duplicates } = self;
        let bad_mode = Arc::new(Mutex::new(None::<String>));
        let seen_mode = Arc::clone(&bad_mode);

        Package::new("approvals")
            .config(move |config, env| {
                *seen_mode.lock().unwrap_or_else(PoisonError::into_inner) =
                    env.get::<String>("APPROVALS_CREATION_MODE").filter(|mode| CreationMode::parse(mode).is_err());
                config.set(Config::from_env(env));
            })
            .migrations(migrations())
            .register(move |app| {
                let registrations = models.clone();
                app.singleton(move |_app| {
                    let registrations = registrations.clone();
                    async move {
                        registrations
                            .iter()
                            .try_fold(Approvals::new(), |approvals, model| (model.register)(approvals))
                            .map_err(Error::into_laravel)
                    }
                });

                for model in &models {
                    (model.listen)(app);
                }
            })
            .boot(move |app| {
                let mode = bad_mode.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let problem = duplicates
                    .first()
                    .map(|morph| format!("The morph name [{morph}] is registered for approvals more than once."))
                    .or_else(|| mode.map(|mode| format!("Unknown approval creation mode [{mode}].")))
                    .or_else(|| app.config().get::<Config>().and_then(Config::problem));

                async move {
                    match problem {
                        Some(problem) => Err(Error::InvalidConfiguration(problem).into_laravel()),
                        None => Ok(()),
                    }
                }
            })
    }
}

/// The service provider with no models registered: add them with [`ApprovalsBuilder`].
pub fn service_provider() -> Package {
    ApprovalsBuilder::new().provider()
}

laravel::db::migrations!(fn migrations = "database/migrations");
