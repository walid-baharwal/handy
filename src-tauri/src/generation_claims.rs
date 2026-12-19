//! Admission-order coordination for one live generation. The application owns
//! this registry under its data lock and handles the durable activation updates.
use std::collections::{BTreeMap, BTreeSet};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GenerationState {
    Reserved,
    Started {
        generation: String,
    },
    Ready {
        generation: String,
    },
    Completed {
        generation: String,
    },
    Failed {
        generation: Option<String>,
        code: &'static str,
    },
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimError {
    IncompatibleSelection,
    ReleasePending,
    UnknownClaim,
    StaleGeneration,
}

pub struct Admission {
    pub lease: Uuid,
    pub first_owner: bool,
    pub progress: watch::Receiver<GenerationState>,
    pub cancelled: watch::Receiver<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Release {
    Retained,
    Final {
        lease: Uuid,
        generation: Option<String>,
    },
}

struct Lease {
    id: Uuid,
    selection: String,
    owners: BTreeSet<String>,
    generation: Option<String>,
    progress: watch::Sender<GenerationState>,
    cancelled: watch::Sender<bool>,
    releasing: bool,
}

#[derive(Default)]
pub struct GenerationClaims {
    leases: BTreeMap<String, Lease>,
}

impl GenerationClaims {
    /// The caller holds its admission lock across receipt acceptance and this
    /// update. The selection is an approved identity, never a credential value.
    pub fn admit(
        &mut self,
        instance: &str,
        activation: &str,
        selection: &str,
    ) -> Result<Admission, ClaimError> {
        let first_owner = !self.leases.contains_key(instance);
        let lease = self.leases.entry(instance.to_owned()).or_insert_with(|| {
            let (progress, _) = watch::channel(GenerationState::Reserved);
            let (cancelled, _) = watch::channel(false);
            Lease {
                id: Uuid::new_v4(),
                selection: selection.into(),
                owners: BTreeSet::new(),
                generation: None,
                progress,
                cancelled,
                releasing: false,
            }
        });
        if lease.releasing {
            return Err(ClaimError::ReleasePending);
        }
        if lease.selection != selection {
            return Err(ClaimError::IncompatibleSelection);
        }
        lease.owners.insert(activation.into());
        Ok(Admission {
            lease: lease.id,
            first_owner,
            progress: lease.progress.subscribe(),
            cancelled: lease.cancelled.subscribe(),
        })
    }

    /// Link shell/engine acknowledgement to the actual runtime generation.
    /// Returns the activation IDs whose durable claims should be updated.
    pub fn started(
        &mut self,
        instance: &str,
        lease_id: Uuid,
        generation: String,
    ) -> Result<Vec<String>, ClaimError> {
        let lease = self.matching(instance, lease_id)?;
        if lease.releasing || lease.generation.is_some() {
            return Err(ClaimError::StaleGeneration);
        }
        lease.generation = Some(generation.clone());
        lease
            .progress
            .send_replace(GenerationState::Started { generation });
        Ok(lease.owners.iter().cloned().collect())
    }

    pub fn observe_ready(
        &mut self,
        instance: &str,
        lease_id: Uuid,
        generation: &str,
    ) -> Result<(), ClaimError> {
        self.observe(
            instance,
            lease_id,
            generation,
            GenerationState::Ready {
                generation: generation.into(),
            },
        )
    }

    pub fn observe_completed(
        &mut self,
        instance: &str,
        lease_id: Uuid,
        generation: &str,
    ) -> Result<(), ClaimError> {
        self.observe(
            instance,
            lease_id,
            generation,
            GenerationState::Completed {
                generation: generation.into(),
            },
        )
    }

    pub fn observe_failed(
        &mut self,
        instance: &str,
        lease_id: Uuid,
        generation: Option<&str>,
        code: &'static str,
    ) -> Result<(), ClaimError> {
        let lease = self.matching(instance, lease_id)?;
        if lease.releasing || lease.generation.as_deref() != generation {
            return Err(ClaimError::StaleGeneration);
        }
        lease.progress.send_replace(GenerationState::Failed {
            generation: generation.map(str::to_owned),
            code,
        });
        Ok(())
    }

    fn observe(
        &mut self,
        instance: &str,
        lease_id: Uuid,
        generation: &str,
        state: GenerationState,
    ) -> Result<(), ClaimError> {
        let lease = self.matching(instance, lease_id)?;
        if lease.releasing || lease.generation.as_deref() != Some(generation) {
            return Err(ClaimError::StaleGeneration);
        }
        lease.progress.send_replace(state);
        Ok(())
    }

    /// Cancels only the final owner. A pending final release keeps the slot
    /// reserved until the caller confirms native cleanup or proves no effects.
    pub fn release(
        &mut self,
        instance: &str,
        lease_id: Uuid,
        activation: &str,
    ) -> Result<Release, ClaimError> {
        let lease = self.matching(instance, lease_id)?;
        if !lease.owners.contains(activation) {
            return Err(ClaimError::UnknownClaim);
        }
        if lease.owners.len() > 1 {
            lease.owners.remove(activation);
            return Ok(Release::Retained);
        }
        lease.releasing = true;
        lease.cancelled.send_replace(true);
        lease.progress.send_replace(GenerationState::Cancelled);
        Ok(Release::Final {
            lease: lease_id,
            generation: lease.generation.clone(),
        })
    }

    /// If cleanup fails, leave the final lease intact so the same activation may retry.
    pub fn finish_release(&mut self, instance: &str, lease_id: Uuid) -> Result<(), ClaimError> {
        if !self.matching(instance, lease_id)?.releasing {
            return Err(ClaimError::UnknownClaim);
        }
        self.leases.remove(instance);
        Ok(())
    }

    pub fn cancel_pending_on_shutdown(&mut self) {
        for lease in self.leases.values_mut() {
            lease.cancelled.send_replace(true);
            lease.progress.send_replace(GenerationState::Cancelled);
        }
    }

    fn matching(&mut self, instance: &str, lease_id: Uuid) -> Result<&mut Lease, ClaimError> {
        self.leases
            .get_mut(instance)
            .filter(|lease| lease.id == lease_id)
            .ok_or(ClaimError::StaleGeneration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_departing_activation_preserves_its_shared_generation_and_probe() {
        let mut registry = GenerationClaims::default();
        let first = registry.admit("db", "first", "image-id").unwrap();
        let second = registry.admit("db", "second", "image-id").unwrap();
        assert!(first.first_owner);
        assert!(!second.first_owner);
        assert_eq!(first.lease, second.lease);
        assert_eq!(
            registry.started("db", first.lease, "gen1".into()).unwrap(),
            ["first", "second"]
        );
        assert_eq!(
            registry.release("db", first.lease, "first"),
            Ok(Release::Retained)
        );
        assert!(!*second.cancelled.borrow());
        assert!(registry.observe_ready("db", second.lease, "gen1").is_ok());
        assert_eq!(
            *second.progress.borrow(),
            GenerationState::Ready {
                generation: "gen1".into()
            }
        );

        assert!(matches!(
            registry.release("db", second.lease, "second"),
            Ok(Release::Final { .. })
        ));
        assert!(*second.cancelled.borrow());
        assert!(matches!(
            registry.admit("db", "another", "image-id"),
            Err(ClaimError::ReleasePending)
        ));
        registry.finish_release("db", second.lease).unwrap();
        let replacement = registry.admit("db", "another", "new-image-id").unwrap();
        assert_ne!(replacement.lease, second.lease);
        assert_eq!(
            registry.observe_ready("db", second.lease, "gen1"),
            Err(ClaimError::StaleGeneration)
        );
    }
}
