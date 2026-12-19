/// Pure selection over image evidence obtained by the caller. The caller
/// supplies only results from its approved CI source and local Docker context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuildInputs<'a> {
    pub revision: &'a str,
    pub platform: &'a str,
    /// Digest of the complete reviewed build recipe and input configuration.
    pub recipe_digest: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CiEvidence<'a> {
    CheckedOnly {
        inputs: BuildInputs<'a>,
    },
    Published {
        inputs: BuildInputs<'a>,
        repository: &'a str,
        digest: &'a str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExactLocalBuild<'a> {
    /// Recorded by the builder after building these exact inputs.
    pub inputs: BuildInputs<'a>,
    pub image_id: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalImage<'a> {
    /// Values from an inspection of the current local Docker context.
    pub image_id: &'a str,
    pub platform: &'a str,
    pub repo_digests: &'a [&'a str],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provenance {
    Published,
    ExactLocalBuild,
    ExplicitLocalId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchImage<'a> {
    LocalId {
        image_id: &'a str,
        platform: &'a str,
        provenance: Provenance,
    },
    RegistryPin {
        repository: &'a str,
        digest: &'a str,
        platform: &'a str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution<'a> {
    Candidate(LaunchImage<'a>),
    RegistryPullRequired,
    CheckedOnly,
    CacheIdentityUnproven,
    NoExactArtifact,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolveError {
    InvalidBuildInputs,
    InvalidPublishedPin,
    InvalidLocalBuild,
    AmbiguousPublishedPin,
    AmbiguousLocalBuild,
}

#[must_use]
pub fn discover_exact_candidate<'a>(
    requested: BuildInputs<'a>,
    ci: &[CiEvidence<'a>],
    local_builds: &[ExactLocalBuild<'a>],
    local_cache: &[LocalImage<'a>],
    allow_registry_pull: bool,
) -> Result<Resolution<'a>, ResolveError> {
    if !valid_revision(requested.revision)
        || !valid_platform(requested.platform)
        || !valid_sha256(requested.recipe_digest)
    {
        return Err(ResolveError::InvalidBuildInputs);
    }

    let mut matched_check = false;
    let mut pin = None;
    for evidence in ci {
        match *evidence {
            CiEvidence::CheckedOnly { inputs } if inputs == requested => {
                matched_check = true;
            }
            CiEvidence::Published {
                inputs,
                repository,
                digest,
            } if inputs == requested => {
                if !valid_repository(repository) || !valid_sha256(digest) {
                    return Err(ResolveError::InvalidPublishedPin);
                }
                if pin
                    .replace((repository, digest))
                    .is_some_and(|known| known != (repository, digest))
                {
                    return Err(ResolveError::AmbiguousPublishedPin);
                }
            }
            _ => {}
        }
    }

    if let Some((repository, digest)) = pin {
        if let Some(image_id) = cached_pin(local_cache, repository, digest, requested.platform) {
            return Ok(Resolution::Candidate(LaunchImage::LocalId {
                image_id,
                platform: requested.platform,
                provenance: Provenance::Published,
            }));
        }
    }

    let mut local_id = None;
    for build in local_builds
        .iter()
        .filter(|build| build.inputs == requested)
    {
        if !valid_sha256(build.image_id) {
            return Err(ResolveError::InvalidLocalBuild);
        }
        if local_cache.iter().any(|artifact| {
            artifact.image_id == build.image_id && artifact.platform == requested.platform
        }) && local_id
            .replace(build.image_id)
            .is_some_and(|previous| previous != build.image_id)
        {
            return Err(ResolveError::AmbiguousLocalBuild);
        }
    }
    if let Some(image_id) = local_id {
        return Ok(Resolution::Candidate(LaunchImage::LocalId {
            image_id,
            platform: requested.platform,
            provenance: Provenance::ExactLocalBuild,
        }));
    }

    if let Some((repository, digest)) = pin {
        if allow_registry_pull {
            return Ok(Resolution::Candidate(LaunchImage::RegistryPin {
                repository,
                digest,
                platform: requested.platform,
            }));
        }
        return Ok(Resolution::RegistryPullRequired);
    }
    if matched_check {
        return Ok(Resolution::CheckedOnly);
    }
    if local_cache
        .iter()
        .any(|artifact| artifact.platform == requested.platform && valid_sha256(artifact.image_id))
    {
        return Ok(Resolution::CacheIdentityUnproven);
    }
    Ok(Resolution::NoExactArtifact)
}

/// A reviewed user selection. Discovery recommendations require a separate selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageSelection<'a> {
    Published {
        repository: &'a str,
        digest: &'a str,
        platform: &'a str,
        pull_requested: bool,
    },
    Local {
        image_id: &'a str,
        platform: &'a str,
    },
    ExactLocalBuild {
        inputs: BuildInputs<'a>,
        image_id: &'a str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionError {
    InvalidArtifact,
    LocalImageUnavailable,
    LocalBuildEvidenceMissing,
    RegistryPullRequired,
}

pub fn resolve_selected<'a>(
    selection: ImageSelection<'a>,
    local_cache: &[LocalImage<'a>],
    local_builds: &[ExactLocalBuild<'a>],
) -> Result<LaunchImage<'a>, SelectionError> {
    match selection {
        ImageSelection::Published {
            repository,
            digest,
            platform,
            pull_requested,
        } => {
            if !valid_repository(repository) || !valid_sha256(digest) || !valid_platform(platform) {
                return Err(SelectionError::InvalidArtifact);
            }
            if let Some(image_id) = cached_pin(local_cache, repository, digest, platform) {
                return Ok(LaunchImage::LocalId {
                    image_id,
                    platform,
                    provenance: Provenance::Published,
                });
            }
            if pull_requested {
                return Ok(LaunchImage::RegistryPin {
                    repository,
                    digest,
                    platform,
                });
            }
            Err(SelectionError::RegistryPullRequired)
        }
        ImageSelection::Local { image_id, platform } => {
            select_local(image_id, platform, Provenance::ExplicitLocalId, local_cache)
        }
        ImageSelection::ExactLocalBuild { inputs, image_id } => {
            if !valid_revision(inputs.revision) || !valid_sha256(inputs.recipe_digest) {
                return Err(SelectionError::InvalidArtifact);
            }
            if !local_builds
                .iter()
                .any(|build| build.inputs == inputs && build.image_id == image_id)
            {
                return Err(SelectionError::LocalBuildEvidenceMissing);
            }
            select_local(
                image_id,
                inputs.platform,
                Provenance::ExactLocalBuild,
                local_cache,
            )
        }
    }
}

fn select_local<'a>(
    image_id: &'a str,
    platform: &'a str,
    provenance: Provenance,
    local_cache: &[LocalImage<'_>],
) -> Result<LaunchImage<'a>, SelectionError> {
    if !valid_sha256(image_id) || !valid_platform(platform) {
        return Err(SelectionError::InvalidArtifact);
    }
    if !local_cache
        .iter()
        .any(|image| image.image_id == image_id && image.platform == platform)
    {
        return Err(SelectionError::LocalImageUnavailable);
    }
    Ok(LaunchImage::LocalId {
        image_id,
        platform,
        provenance,
    })
}

fn cached_pin<'a>(
    local_cache: &[LocalImage<'a>],
    repository: &str,
    digest: &str,
    platform: &str,
) -> Option<&'a str> {
    local_cache
        .iter()
        .find(|artifact| {
            artifact.platform == platform
                && valid_sha256(artifact.image_id)
                && has_pin(artifact.repo_digests, repository, digest)
        })
        .map(|artifact| artifact.image_id)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeVerification {
    Verified,
    Mismatch,
    Unknown,
}

/// An inspect result must come from the actual launched container's image ID.
/// For registry launches, query the corresponding image, not a mutable tag.
pub fn verify_running_image(
    expected: LaunchImage<'_>,
    observation: Option<LocalImage<'_>>,
) -> RuntimeVerification {
    use RuntimeVerification::{Mismatch, Unknown, Verified};
    let Some(observed) = observation else {
        return Unknown;
    };
    let expected_platform = match expected {
        LaunchImage::LocalId { platform, .. } | LaunchImage::RegistryPin { platform, .. } => {
            platform
        }
    };
    if !valid_platform(observed.platform) || !valid_sha256(observed.image_id) {
        return Unknown;
    }
    if observed.platform != expected_platform {
        return Mismatch;
    }
    match expected {
        LaunchImage::LocalId { image_id, .. } if image_id == observed.image_id => Verified,
        LaunchImage::LocalId { .. } => Mismatch,
        LaunchImage::RegistryPin {
            repository, digest, ..
        } => {
            if has_pin(observed.repo_digests, repository, digest) {
                Verified
            } else if observed.repo_digests.iter().any(|reference| {
                reference
                    .split_once('@')
                    .is_some_and(|(name, digest)| name == repository && valid_sha256(digest))
            }) {
                Mismatch
            } else {
                Unknown
            }
        }
    }
}

fn has_pin(references: &[&str], repository: &str, digest: &str) -> bool {
    references
        .iter()
        .any(|reference| reference.split_once('@') == Some((repository, digest)))
}

pub(crate) fn valid_platform(platform: &str) -> bool {
    let segments = platform.split('/');
    let count = segments.clone().count();
    (2..=3).contains(&count)
        && segments.into_iter().all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

fn valid_revision(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && lower_hex(revision)
}

pub(crate) fn valid_sha256(digest: &str) -> bool {
    digest
        .strip_prefix("sha256:")
        .is_some_and(|value| value.len() == 64 && lower_hex(value))
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn valid_repository(repository: &str) -> bool {
    // A published pin names a repository, never a tag or an image ID. Registry
    // host and port are permitted in the first path component.
    let Some((host, path)) = repository.split_once('/') else {
        return false;
    };
    let hostname = |name: &str| {
        !name.is_empty()
            && name.split('.').all(|label| {
                !label.is_empty()
                    && label.as_bytes()[0].is_ascii_alphanumeric()
                    && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                    && label.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
    };
    let valid_host = match host.split_once(':') {
        Some((name, port)) => {
            hostname(name)
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port != 0)
        }
        None => (host.contains('.') || host == "localhost") && hostname(host),
    };
    valid_host
        && path.split('/').all(|part| {
            !part.is_empty()
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
                && part.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "registry.example.test/project/app";
    const MANIFEST: &str =
        "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const IMAGE: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    const OTHER: &str = "sha256:3333333333333333333333333333333333333333333333333333333333333333";
    const INPUTS: BuildInputs<'static> = BuildInputs {
        revision: "cccccccccccccccccccccccccccccccccccccccc",
        platform: "linux/arm64",
        recipe_digest: "sha256:4444444444444444444444444444444444444444444444444444444444444444",
    };
    const CHECKED: CiEvidence<'static> = CiEvidence::CheckedOnly { inputs: INPUTS };
    const PUBLISHED: CiEvidence<'static> = CiEvidence::Published {
        inputs: INPUTS,
        repository: REPO,
        digest: MANIFEST,
    };
    const LOCAL: ExactLocalBuild<'static> = ExactLocalBuild {
        inputs: INPUTS,
        image_id: IMAGE,
    };

    fn cached<'a>(image_id: &'a str, repo_digests: &'a [&'a str]) -> LocalImage<'a> {
        LocalImage {
            image_id,
            platform: INPUTS.platform,
            repo_digests,
        }
    }

    #[test]
    fn checked_only_and_cache_only_have_no_launch_action() {
        assert_eq!(
            discover_exact_candidate(INPUTS, &[CHECKED], &[], &[cached(IMAGE, &[])], true),
            Ok(Resolution::CheckedOnly)
        );
        assert_eq!(
            discover_exact_candidate(INPUTS, &[], &[], &[cached(IMAGE, &[])], true),
            Ok(Resolution::CacheIdentityUnproven)
        );
        assert_eq!(
            discover_exact_candidate(INPUTS, &[CHECKED], &[], &[], true),
            Ok(Resolution::CheckedOnly)
        );
    }

    #[test]
    fn verified_cached_manifest_wins_and_does_not_require_registry_access() {
        let pin = format!("{REPO}@{MANIFEST}");
        let references = [pin.as_str()];
        let observed = cached(OTHER, &references);
        let expected = LaunchImage::LocalId {
            image_id: OTHER,
            platform: INPUTS.platform,
            provenance: Provenance::Published,
        };
        assert_eq!(
            discover_exact_candidate(
                INPUTS,
                &[PUBLISHED],
                &[LOCAL],
                &[cached(IMAGE, &[]), observed],
                false
            ),
            Ok(Resolution::Candidate(expected)),
        );
        assert_eq!(
            verify_running_image(expected, Some(observed)),
            RuntimeVerification::Verified
        );
        assert_eq!(
            verify_running_image(expected, Some(cached(IMAGE, &references))),
            RuntimeVerification::Mismatch
        );
    }

    #[test]
    fn exact_present_local_build_avoids_pull_but_revision_alone_does_not() {
        let expected = LaunchImage::LocalId {
            image_id: IMAGE,
            platform: INPUTS.platform,
            provenance: Provenance::ExactLocalBuild,
        };
        let cache = [cached(IMAGE, &[])];
        assert_eq!(
            discover_exact_candidate(INPUTS, &[PUBLISHED], &[LOCAL], &cache, false),
            Ok(Resolution::Candidate(expected))
        );
        assert_eq!(
            discover_exact_candidate(INPUTS, &[PUBLISHED], &[LOCAL], &[], false),
            Ok(Resolution::RegistryPullRequired)
        );
        let different_recipe = BuildInputs {
            recipe_digest: OTHER,
            ..INPUTS
        };
        assert_eq!(
            discover_exact_candidate(different_recipe, &[PUBLISHED], &[LOCAL], &cache, false),
            Ok(Resolution::CacheIdentityUnproven)
        );
        let different_platform = BuildInputs {
            platform: "linux/amd64",
            ..INPUTS
        };
        assert_eq!(
            discover_exact_candidate(different_platform, &[PUBLISHED], &[LOCAL], &cache, true),
            Ok(Resolution::NoExactArtifact)
        );
    }

    #[test]
    fn cold_launch_requires_explicit_pull_and_running_pin_evidence() {
        assert_eq!(
            discover_exact_candidate(INPUTS, &[PUBLISHED], &[], &[], false),
            Ok(Resolution::RegistryPullRequired)
        );
        let expected = LaunchImage::RegistryPin {
            repository: REPO,
            digest: MANIFEST,
            platform: INPUTS.platform,
        };
        assert_eq!(
            discover_exact_candidate(INPUTS, &[PUBLISHED], &[], &[], true),
            Ok(Resolution::Candidate(expected))
        );
        assert_eq!(
            verify_running_image(expected, None),
            RuntimeVerification::Unknown
        );
        assert_eq!(
            verify_running_image(expected, Some(cached(IMAGE, &[]))),
            RuntimeVerification::Unknown
        );
        let different = format!("{REPO}@{OTHER}");
        assert_eq!(
            verify_running_image(expected, Some(cached(IMAGE, &[&different]))),
            RuntimeVerification::Mismatch
        );
        let same = format!("{REPO}@{MANIFEST}");
        assert_eq!(
            verify_running_image(expected, Some(cached(IMAGE, &[&same]))),
            RuntimeVerification::Verified
        );
        let references = [same.as_str()];
        let wrong_platform = LocalImage {
            platform: "linux/amd64",
            ..cached(IMAGE, &references)
        };
        assert_eq!(
            verify_running_image(expected, Some(wrong_platform)),
            RuntimeVerification::Mismatch
        );
    }

    #[test]
    fn explicit_selection_never_substitutes_an_artifact() {
        let selection = ImageSelection::Published {
            repository: REPO,
            digest: MANIFEST,
            platform: INPUTS.platform,
            pull_requested: false,
        };
        let local_cache = [cached(IMAGE, &[])];
        assert_eq!(
            resolve_selected(selection, &local_cache, &[LOCAL]),
            Err(SelectionError::RegistryPullRequired)
        );
        let local = ImageSelection::Local {
            image_id: IMAGE,
            platform: INPUTS.platform,
        };
        assert_eq!(
            resolve_selected(local, &[cached(OTHER, &[])], &[LOCAL]),
            Err(SelectionError::LocalImageUnavailable)
        );
        assert_eq!(
            resolve_selected(local, &local_cache, &[LOCAL]),
            Ok(LaunchImage::LocalId {
                image_id: IMAGE,
                platform: INPUTS.platform,
                provenance: Provenance::ExplicitLocalId,
            })
        );
    }

    #[test]
    fn explicit_exact_local_build_rechecks_record_and_cache() {
        let selection = ImageSelection::ExactLocalBuild {
            inputs: INPUTS,
            image_id: IMAGE,
        };
        let local_cache = [cached(IMAGE, &[])];
        assert_eq!(
            resolve_selected(selection, &local_cache, &[]),
            Err(SelectionError::LocalBuildEvidenceMissing)
        );
        assert_eq!(
            resolve_selected(selection, &[], &[LOCAL]),
            Err(SelectionError::LocalImageUnavailable)
        );
        assert_eq!(
            resolve_selected(selection, &local_cache, &[LOCAL]),
            Ok(LaunchImage::LocalId {
                image_id: IMAGE,
                platform: INPUTS.platform,
                provenance: Provenance::ExactLocalBuild,
            })
        );
    }

    #[test]
    fn invalid_pins_and_conflicting_artifacts_fail_closed() {
        let untrusted = CiEvidence::Published {
            inputs: INPUTS,
            repository: "https://secret@registry.example.test/app",
            digest: MANIFEST,
        };
        assert_eq!(
            discover_exact_candidate(INPUTS, &[untrusted], &[LOCAL], &[cached(IMAGE, &[])], false),
            Err(ResolveError::InvalidPublishedPin)
        );
        let conflict = CiEvidence::Published {
            inputs: INPUTS,
            repository: REPO,
            digest: OTHER,
        };
        assert_eq!(
            discover_exact_candidate(INPUTS, &[PUBLISHED, conflict], &[], &[], true),
            Err(ResolveError::AmbiguousPublishedPin)
        );
        let other = ExactLocalBuild {
            inputs: INPUTS,
            image_id: OTHER,
        };
        assert_eq!(
            discover_exact_candidate(
                INPUTS,
                &[],
                &[LOCAL, other],
                &[cached(IMAGE, &[]), cached(OTHER, &[])],
                false
            ),
            Err(ResolveError::AmbiguousLocalBuild)
        );
    }
}
