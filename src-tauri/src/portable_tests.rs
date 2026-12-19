use super::*;
use serde_json::json;

const FIXTURE: &[u8] = include_bytes!("../../docs/portable/fixtures/nested-recipe.json");

fn fixture() -> PortableBundle {
    PortableBundle::parse(FIXTURE).unwrap()
}

#[test]
fn validated_bundle_preserves_dependency_closure_and_projects_deterministically() {
    let bundle = fixture();
    let exported = bundle.clone().select().unwrap();
    let json = serde_json::to_vec(&exported).unwrap();
    assert_eq!(PortableBundle::parse(&json).unwrap(), bundle);
    assert_eq!(exported.services.len(), 2);
    assert_eq!(
        exported.services[1].dependencies[0].condition,
        DependencyCondition::Ready
    );
    assert_eq!(exported.recipes.len(), 2);
    assert_eq!(exported.slots.len(), 5);
}

#[test]
fn unrelated_records_are_pruned_for_export_and_rejected_on_import() {
    let mut bundle = fixture();
    let mut unrelated = bundle.services[0].clone();
    unrelated.id = "unrelated".into();
    bundle.services.push(unrelated);
    bundle.projects[0].members.push("unrelated".into());
    assert_eq!(bundle.validate(), Err(PortableError::UnrelatedRecord));
    assert_eq!(bundle.select().unwrap(), fixture());
}

#[test]
fn input_rejects_private_wiring_unknown_versions_and_limits() {
    let mut json: serde_json::Value = serde_json::from_slice(FIXTURE).unwrap();
    json["services"][0]["command"] = json!("should never be accepted");
    assert_eq!(
        PortableBundle::parse(&serde_json::to_vec(&json).unwrap()),
        Err(PortableError::InvalidJson),
    );
    json["formatVersion"] = json!(42);
    assert_eq!(
        PortableBundle::parse(&serde_json::to_vec(&json).unwrap()),
        Err(PortableError::UnsupportedVersion),
    );
    let deep = format!(
        "{}0{}",
        "[".repeat(MAX_JSON_DEPTH + 1),
        "]".repeat(MAX_JSON_DEPTH + 1)
    );
    assert_eq!(
        PortableBundle::parse(deep.as_bytes()),
        Err(PortableError::LimitsExceeded)
    );
    assert_eq!(
        PortableBundle::parse(&vec![b' '; MAX_PORTABLE_BYTES + 1]),
        Err(PortableError::LimitsExceeded)
    );
}

#[test]
fn duplicate_ids_cycles_and_unsafe_paths_are_rejected() {
    let mut bundle = fixture();
    bundle.slots[0].id = bundle.services[0].id.clone();
    assert_eq!(bundle.validate(), Err(PortableError::DuplicateId));

    let mut bundle = fixture();
    bundle.services[0].dependencies.push(DependencyEdge {
        service_id: "worker".into(),
        condition: DependencyCondition::Started,
    });
    assert_eq!(bundle.validate(), Err(PortableError::Cycle));

    let mut bundle = fixture();
    let first = bundle.recipes[0].id.clone();
    bundle.recipes[1].targets.push(TargetRef {
        kind: TargetKind::Recipe,
        id: first,
    });
    assert_eq!(bundle.validate(), Err(PortableError::Cycle));

    for path in [
        "/home/fixture",
        "C:\\fixture",
        "../escape",
        "folder/../../escape",
    ] {
        let mut bundle = fixture();
        bundle.services[0].cwd = path.into();
        assert_eq!(bundle.validate(), Err(PortableError::UnsafeField), "{path}");
    }
}

#[test]
fn imports_create_fresh_ids_and_only_reuse_explicit_compatible_bindings() {
    let bundle = fixture();
    let mut existing = ExistingDefinitions::default();
    existing.slots.insert(
        "local-root".into(),
        BindingSlot {
            id: "local-root".into(),
            name: "Existing selected local project folder".into(),
            kind: SlotKind::ProjectRoot,
        },
    );
    existing.resolved_slots.insert("local-root".into());
    let plan = preview_import(&bundle, &existing, &[]).unwrap();
    assert_ne!(plan.mapping["root"], "local-root");
    assert_eq!(plan.missing_bindings.len(), bundle.slots.len());

    let plan = preview_import(
        &bundle,
        &existing,
        &[ReuseChoice {
            bundle_id: "root".into(),
            local_id: "local-root".into(),
        }],
    )
    .unwrap();
    assert_eq!(plan.mapping["root"], "local-root");
    assert_eq!(plan.reused.len(), 1);
    // Reusing the logical role does not approve a folder for the new project.
    assert!(plan.missing_bindings.iter().any(|slot| slot.id == "root"));

    assert_eq!(
        preview_import(
            &bundle,
            &existing,
            &[ReuseChoice {
                bundle_id: "api-health".into(),
                local_id: "local-root".into(),
            }]
        ),
        Err(PortableError::ReuseConflict),
    );
}

#[test]
fn export_remaps_local_ids_and_never_carries_known_secret_display_text() {
    use crate::security::Environment;
    use std::collections::BTreeMap;

    let mut catalog = fixture();
    let display_secret = "fixture-private-display-value";
    let local_id = "private-local-identifier".repeat(12);
    catalog.services[0].id.clone_from(&local_id);
    catalog.services[0].name = display_secret.into();
    catalog.services[1].dependencies[0]
        .service_id
        .clone_from(&local_id);
    catalog.projects[0].members[0].clone_from(&local_id);
    let env = Environment::from_values(BTreeMap::from([(
        "PORTABLE_TEST_SECRET".into(),
        display_secret.into(),
    )]));
    let exported = project_export(catalog, &env).unwrap();
    let serialized = serde_json::to_string(&exported).unwrap();
    assert!(!serialized.contains(display_secret));
    assert!(!serialized.contains(&local_id));
    assert!(exported
        .omissions
        .iter()
        .any(|omission| omission.message.contains("display label")));
    assert!(PortableBundle::parse(&serde_json::to_vec(&exported.bundle).unwrap()).is_ok());
}

#[test]
fn only_pinned_published_images_fit_a_portable_artifact() {
    let mut bundle = fixture();
    bundle.slots.retain(|slot| slot.id != "api-launch");
    bundle.slots.push(BindingSlot {
        id: "engine".into(),
        name: "Approved local container engine".into(),
        kind: SlotKind::DockerEngine,
    });
    bundle.services[0].launch = LaunchSpec::PublishedContainer {
        image: PublishedImage {
            repository: "ghcr.io/handy-fixture/api".into(),
            digest: format!("sha256:{}", "b".repeat(64)),
            platform: "linux/amd64".into(),
        },
        engine_slot: "engine".into(),
    };
    assert!(bundle.validate().is_ok());
    let LaunchSpec::PublishedContainer { image, .. } = &mut bundle.services[0].launch else {
        panic!("fixture must contain a published image");
    };
    image.digest = "latest".into();
    assert_eq!(bundle.validate(), Err(PortableError::UnsafeField));
}

#[test]
fn readiness_edges_require_observable_prerequisites() {
    let mut bundle = fixture();
    bundle.services[0].probe = None;
    assert_eq!(bundle.validate(), Err(PortableError::InvalidReference));
}

#[test]
fn portable_registry_pins_exclude_private_address_forms() {
    assert!(portable_repository("ghcr.io/handy-fixture/api"));
    for repository in [
        "localhost/team/api",
        "127.0.0.1/team/api",
        "registry.corp.internal/team/api",
        "registry.example.test:5000/team/api",
    ] {
        assert!(!portable_repository(repository), "{repository}");
    }
}

#[test]
fn portable_container_jobs_can_satisfy_completion_but_cannot_run_process_probes() {
    let mut bundle = fixture();
    bundle
        .slots
        .retain(|slot| !matches!(slot.id.as_str(), "api-launch" | "api-health" | "api-tree"));
    bundle.slots.push(BindingSlot {
        id: "engine".into(),
        name: "Approved container engine".into(),
        kind: SlotKind::DockerEngine,
    });
    bundle.slots.push(BindingSlot {
        id: "image".into(),
        name: "Local immutable image".into(),
        kind: SlotKind::ContainerImage,
    });
    let job = &mut bundle.services[0];
    job.launch = LaunchSpec::BoundContainer {
        image_slot: "image".into(),
        engine_slot: "engine".into(),
    };
    job.one_shot = true;
    job.probe = None;
    job.bindings.clear();
    bundle.services[1].dependencies[0].condition = DependencyCondition::Completed;
    let exported = project_export(
        bundle.clone(),
        &crate::security::Environment::from_values(BTreeMap::new()),
    )
    .unwrap();
    let parsed = PortableBundle::parse(&serde_json::to_vec(&exported.bundle).unwrap()).unwrap();
    assert!(parsed
        .services
        .iter()
        .any(|service| service.one_shot
            && matches!(&service.launch, LaunchSpec::BoundContainer { .. })));
    assert!(parsed
        .services
        .iter()
        .flat_map(|service| &service.dependencies)
        .any(|edge| edge.condition == DependencyCondition::Completed));

    bundle.slots.push(BindingSlot {
        id: "process-probe".into(),
        name: "Local process readiness".into(),
        kind: SlotKind::LocalProbe,
    });
    bundle.services[0].probe = Some(ProbeSpec::Local {
        slot: "process-probe".into(),
    });
    assert_eq!(bundle.validate(), Err(PortableError::InvalidReference));
}

#[test]
fn compose_portability_carries_typed_slots_and_an_optional_exact_pin() {
    let mut bundle = fixture();
    bundle.slots.retain(|slot| slot.id != "api-launch");
    bundle.slots.extend([
        BindingSlot {
            id: "compose-engine".into(),
            name: "Approved Docker engine".into(),
            kind: SlotKind::DockerEngine,
        },
        BindingSlot {
            id: "compose-source".into(),
            name: "Approved Compose source".into(),
            kind: SlotKind::ComposeSource,
        },
    ]);
    let selection = |image| LaunchSpec::ComposeService {
        engine_slot: "compose-engine".into(),
        source_slot: "compose-source".into(),
        image,
    };
    bundle.services[0].launch = selection(None);
    let selected = bundle.clone().select().unwrap();
    assert!(selected
        .slots
        .iter()
        .any(|slot| slot.id == "compose-source"));
    let local = serde_json::to_value(&selected).unwrap();
    assert!(local["services"][0]["launch"].get("image").is_none());
    assert_eq!(
        PortableBundle::parse(local.to_string().as_bytes()).unwrap(),
        selected
    );

    let image = PublishedImage {
        repository: "ghcr.io/handy-fixture/api".into(),
        digest: format!("sha256:{}", "b".repeat(64)),
        platform: "linux/amd64".into(),
    };
    bundle.services[0].launch = selection(Some(image.clone()));
    let pinned = serde_json::to_value(&bundle).unwrap();
    assert_eq!(
        pinned["services"][0]["launch"]["image"]["digest"],
        image.digest
    );
    assert!(PortableBundle::parse(pinned.to_string().as_bytes()).is_ok());

    let mut executable_source = pinned;
    executable_source["services"][0]["launch"]["composePath"] = json!("creator/compose.json");
    assert!(matches!(
        PortableBundle::parse(executable_source.to_string().as_bytes()),
        Err(PortableError::InvalidJson)
    ));
    let mut private = image;
    private.repository = "localhost/handy-fixture/api".into();
    bundle.services[0].launch = selection(Some(private));
    assert_eq!(bundle.validate(), Err(PortableError::UnsafeField));

    bundle.services[0].launch = selection(None);
    bundle
        .slots
        .iter_mut()
        .find(|slot| slot.id == "compose-source")
        .unwrap()
        .kind = SlotKind::Worktree;
    assert_eq!(bundle.validate(), Err(PortableError::InvalidReference));
}
