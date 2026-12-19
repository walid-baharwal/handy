use super::image_source::{
    resolve_selected, ExactLocalBuild, ImageSelection, LaunchImage, LocalImage, SelectionError,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scope<'a> {
    pub lab_id: &'a str,
    pub service_id: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Availability<'a> {
    Selectable(ImageSelection<'a>),
    CheckedOnly,
    Archived,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Candidate<'a> {
    pub scope: Scope<'a>,
    pub candidate_id: &'a str,
    /// Stable ID of the configured repository, registry, or local build source.
    pub source_id: &'a str,
    pub pull_request: Option<u64>,
    pub commit: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub recorded_at: u64,
    pub availability: Availability<'a>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CandidateFilter<'a> {
    pub source_id: Option<&'a str>,
    pub pull_request: Option<u64>,
    pub commit: Option<&'a str>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct CandidatePage<'a> {
    pub candidates: Vec<Candidate<'a>>,
    pub next_cursor: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogError {
    InvalidLimit,
    AmbiguousCandidate,
    CandidateNotFound,
    CandidateUnavailable,
    OwnershipConflict,
    StalePreview,
    Artifact(SelectionError),
}

/// Filter a snapshot of previously validated source records. Fetch/refresh is
/// a separate explicit operation, and tag associations only describe evidence.
pub fn list<'a>(
    scope: Scope<'a>,
    records: &[Candidate<'a>],
    filter: CandidateFilter<'_>,
    after: Option<&str>,
    limit: usize,
) -> Result<CandidatePage<'a>, CatalogError> {
    if !(1..=200).contains(&limit) {
        return Err(CatalogError::InvalidLimit);
    }
    let mut candidates: Vec<_> = records
        .iter()
        .filter(|record| record.scope == scope)
        .copied()
        .collect();
    candidates.sort_unstable_by_key(|candidate| candidate.candidate_id);
    if candidates
        .windows(2)
        .any(|pair| pair[0].candidate_id == pair[1].candidate_id)
    {
        return Err(CatalogError::AmbiguousCandidate);
    }
    let mut candidates: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| {
            after.is_none_or(|cursor| candidate.candidate_id > cursor)
                && filter.source_id.is_none_or(|id| id == candidate.source_id)
                && filter
                    .pull_request
                    .is_none_or(|number| Some(number) == candidate.pull_request)
                && filter
                    .commit
                    .is_none_or(|commit| Some(commit) == candidate.commit)
        })
        .take(limit + 1)
        .collect();
    let next_cursor = if candidates.len() > limit {
        candidates.pop();
        candidates.last().map(|candidate| candidate.candidate_id)
    } else {
        None
    };
    Ok(CandidatePage {
        candidates,
        next_cursor,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CurrentVersion<'a> {
    pub scope: Scope<'a>,
    pub generation_id: &'a str,
    pub selection: ImageSelection<'a>,
    pub previous: Option<ImageSelection<'a>>,
    pub owner_ids: &'a [&'a str],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewTarget<'a> {
    Candidate(Candidate<'a>),
    Previous,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VersionPreview<'a> {
    scope: Scope<'a>,
    generation_id: &'a str,
    current: ImageSelection<'a>,
    replacement: ImageSelection<'a>,
    owner_id: &'a str,
    target: PreviewTarget<'a>,
}

impl<'a> VersionPreview<'a> {
    pub fn scope(&self) -> Scope<'a> {
        self.scope
    }

    pub fn generation_id(&self) -> &'a str {
        self.generation_id
    }

    pub fn current(&self) -> ImageSelection<'a> {
        self.current
    }

    pub fn replacement(&self) -> ImageSelection<'a> {
        self.replacement
    }
}

pub fn preview_switch<'a>(
    current: CurrentVersion<'a>,
    records: &[Candidate<'a>],
    candidate_id: &str,
    owner_id: &'a str,
    pull_requested: bool,
) -> Result<VersionPreview<'a>, CatalogError> {
    let candidate = find_candidate(current.scope, records, candidate_id)?;
    let Availability::Selectable(selection) = candidate.availability else {
        return Err(CatalogError::CandidateUnavailable);
    };
    preview(
        current,
        owner_id,
        selection,
        PreviewTarget::Candidate(candidate),
        pull_requested,
    )
}

pub fn preview_restore<'a>(
    current: CurrentVersion<'a>,
    owner_id: &'a str,
    pull_requested: bool,
) -> Result<VersionPreview<'a>, CatalogError> {
    let previous = current.previous.ok_or(CatalogError::CandidateUnavailable)?;
    preview(
        current,
        owner_id,
        previous,
        PreviewTarget::Previous,
        pull_requested,
    )
}

fn find_candidate<'a>(
    scope: Scope<'a>,
    records: &[Candidate<'a>],
    candidate_id: &str,
) -> Result<Candidate<'a>, CatalogError> {
    let mut matches = records
        .iter()
        .filter(|record| record.scope == scope && record.candidate_id == candidate_id);
    let first = matches.next().ok_or(CatalogError::CandidateNotFound)?;
    if matches.next().is_some() {
        return Err(CatalogError::AmbiguousCandidate);
    }
    Ok(*first)
}

fn preview<'a>(
    current: CurrentVersion<'a>,
    owner_id: &'a str,
    replacement: ImageSelection<'a>,
    target: PreviewTarget<'a>,
    pull_requested: bool,
) -> Result<VersionPreview<'a>, CatalogError> {
    if current.owner_ids != [owner_id] {
        return Err(CatalogError::OwnershipConflict);
    }
    Ok(VersionPreview {
        scope: current.scope,
        generation_id: current.generation_id,
        current: with_pull(current.selection, false),
        replacement: with_pull(replacement, pull_requested),
        owner_id,
        target,
    })
}

fn with_pull(selection: ImageSelection<'_>, pull_requested: bool) -> ImageSelection<'_> {
    match selection {
        ImageSelection::Published {
            repository,
            digest,
            platform,
            ..
        } => ImageSelection::Published {
            repository,
            digest,
            platform,
            pull_requested,
        },
        other => other,
    }
}

/// Run under the instance's lifecycle admission guard. The result must be
/// verified locally before stopping the current generation. Store the previous
/// selection only after the replacement launch succeeds.
pub fn revalidate<'a>(
    preview: VersionPreview<'a>,
    current: CurrentVersion<'_>,
    current_records: &[Candidate<'_>],
    local_cache: &[LocalImage<'a>],
    local_builds: &[ExactLocalBuild<'a>],
) -> Result<LaunchImage<'a>, CatalogError> {
    if current.owner_ids != [preview.owner_id] {
        return Err(CatalogError::OwnershipConflict);
    }
    if current.scope != preview.scope
        || current.generation_id != preview.generation_id
        || with_pull(current.selection, false) != preview.current
    {
        return Err(CatalogError::StalePreview);
    }
    let unchanged = match preview.target {
        PreviewTarget::Candidate(candidate) => {
            find_candidate(preview.scope, current_records, candidate.candidate_id)
                .is_ok_and(|now| now == candidate)
        }
        PreviewTarget::Previous => current.previous.is_some_and(|selection| {
            with_pull(selection, false) == with_pull(preview.replacement, false)
        }),
    };
    if !unchanged {
        return Err(CatalogError::StalePreview);
    }
    resolve_selected(preview.replacement, local_cache, local_builds).map_err(CatalogError::Artifact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_bindings::image_source::{
        verify_running_image, Provenance, RuntimeVerification,
    };

    const API: Scope<'static> = Scope {
        lab_id: "fixture-lab",
        service_id: "api",
    };
    const WORKER: Scope<'static> = Scope {
        lab_id: "fixture-lab",
        service_id: "worker",
    };
    const OTHER_LAB_API: Scope<'static> = Scope {
        lab_id: "fixture-other",
        service_id: "api",
    };
    const REPOSITORY: &str = "registry.example.test/fixture/api";
    const PLATFORM: &str = "linux/amd64";
    const FIRST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const SECOND: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    const FIRST_ID: &str =
        "sha256:3333333333333333333333333333333333333333333333333333333333333333";
    const SECOND_ID: &str =
        "sha256:4444444444444444444444444444444444444444444444444444444444444444";
    const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn published(digest: &str) -> ImageSelection<'_> {
        ImageSelection::Published {
            repository: REPOSITORY,
            digest,
            platform: PLATFORM,
            pull_requested: false,
        }
    }

    fn candidate(
        scope: Scope<'static>,
        candidate_id: &'static str,
        availability: Availability<'static>,
        pull_request: u64,
        commit: &'static str,
    ) -> Candidate<'static> {
        Candidate {
            scope,
            candidate_id,
            source_id: "fixture-origin",
            pull_request: Some(pull_request),
            commit: Some(commit),
            tag: Some("fixture-tag"),
            recorded_at: 1000,
            availability,
        }
    }

    fn current(generation_id: &str) -> CurrentVersion<'_> {
        CurrentVersion {
            scope: API,
            generation_id,
            selection: published(FIRST),
            previous: None,
            owner_ids: &["solo-owner"],
        }
    }

    #[test]
    fn listing_filters_by_exact_scope_pr_and_commit_before_pagination() {
        let first = candidate(
            API,
            "a",
            Availability::Selectable(published(FIRST)),
            1,
            COMMIT_A,
        );
        let second = candidate(
            API,
            "b",
            Availability::Selectable(published(SECOND)),
            1,
            COMMIT_B,
        );
        let records = [
            candidate(WORKER, "a", Availability::Archived, 1, COMMIT_A),
            candidate(OTHER_LAB_API, "a", Availability::CheckedOnly, 1, COMMIT_A),
            second,
            first,
        ];
        let page = list(
            API,
            &records,
            CandidateFilter {
                pull_request: Some(1),
                ..CandidateFilter::default()
            },
            None,
            1,
        )
        .unwrap();
        assert_eq!(page.candidates, [first]);
        assert_eq!(page.next_cursor, Some("a"));
        assert_eq!(
            list(
                API,
                &records,
                CandidateFilter::default(),
                page.next_cursor,
                1
            )
            .unwrap()
            .candidates,
            [second]
        );
        assert_eq!(
            list(
                API,
                &records,
                CandidateFilter {
                    commit: Some(COMMIT_B),
                    ..CandidateFilter::default()
                },
                None,
                10
            )
            .unwrap()
            .candidates,
            [second]
        );
        assert_eq!(
            list(API, &[first, first], CandidateFilter::default(), None, 10),
            Err(CatalogError::AmbiguousCandidate)
        );
    }

    #[test]
    fn switch_binds_generation_candidate_scope_and_exclusive_owner() {
        let record = candidate(
            API,
            "b",
            Availability::Selectable(published(SECOND)),
            2,
            COMMIT_B,
        );
        let records = [record];
        let before = current("generation-1");
        let preview = preview_switch(before, &records, "b", "solo-owner", false).unwrap();
        assert_eq!(preview.scope(), API);
        assert_eq!(preview.generation_id(), "generation-1");
        assert_eq!(preview.current(), published(FIRST));
        assert_eq!(preview.replacement(), published(SECOND));
        assert_eq!(
            revalidate(preview, current("generation-newer"), &records, &[], &[]),
            Err(CatalogError::StalePreview)
        );
        assert_eq!(
            revalidate(
                preview,
                CurrentVersion {
                    scope: WORKER,
                    ..before
                },
                &records,
                &[],
                &[]
            ),
            Err(CatalogError::StalePreview)
        );
        assert_eq!(
            revalidate(
                preview,
                CurrentVersion {
                    owner_ids: &["solo-owner", "neighbor-owner"],
                    ..before
                },
                &records,
                &[],
                &[]
            ),
            Err(CatalogError::OwnershipConflict),
        );
        let changed = Candidate {
            availability: Availability::Selectable(published(FIRST)),
            ..record
        };
        assert_eq!(
            revalidate(preview, before, &[changed], &[], &[]),
            Err(CatalogError::StalePreview)
        );
        assert_eq!(
            revalidate(preview, before, &records, &[], &[]),
            Err(CatalogError::Artifact(SelectionError::RegistryPullRequired))
        );
    }

    #[test]
    fn restore_rechecks_previous_pin_and_requires_its_own_pull_decision() {
        let record = candidate(
            API,
            "b",
            Availability::Selectable(published(SECOND)),
            2,
            COMMIT_B,
        );
        let records = [record];
        let initial = current("generation-1");
        let switch = preview_switch(initial, &records, "b", "solo-owner", true).unwrap();

        let new_pin = format!("{REPOSITORY}@{SECOND}");
        let refs = [new_pin.as_str()];
        let replacement = LocalImage {
            image_id: SECOND_ID,
            platform: PLATFORM,
            repo_digests: &refs,
        };
        let approved = revalidate(switch, initial, &records, &[replacement], &[]).unwrap();
        assert_eq!(
            verify_running_image(approved, Some(replacement)),
            RuntimeVerification::Verified
        );

        let prior = ImageSelection::Published {
            repository: REPOSITORY,
            digest: FIRST,
            platform: PLATFORM,
            pull_requested: true,
        };
        let switched = CurrentVersion {
            generation_id: "generation-2",
            selection: published(SECOND),
            previous: Some(prior),
            ..initial
        };
        let restore = preview_restore(switched, "solo-owner", false).unwrap();
        assert_eq!(restore.replacement(), published(FIRST));
        assert_eq!(
            revalidate(restore, switched, &[], &[replacement], &[]),
            Err(CatalogError::Artifact(SelectionError::RegistryPullRequired))
        );
        let previous_pin = format!("{REPOSITORY}@{FIRST}");
        let prior_refs = [previous_pin.as_str()];
        let cached_previous = LocalImage {
            image_id: FIRST_ID,
            platform: PLATFORM,
            repo_digests: &prior_refs,
        };
        let expected = LaunchImage::LocalId {
            image_id: FIRST_ID,
            platform: PLATFORM,
            provenance: Provenance::Published,
        };
        assert_eq!(
            revalidate(restore, switched, &[], &[cached_previous], &[]),
            Ok(expected)
        );
        assert_eq!(
            verify_running_image(expected, Some(replacement)),
            RuntimeVerification::Mismatch
        );
        assert_eq!(
            verify_running_image(expected, Some(cached_previous)),
            RuntimeVerification::Verified
        );
    }

    #[test]
    fn checked_and_archived_records_remain_informational() {
        let checked = candidate(API, "check", Availability::CheckedOnly, 2, COMMIT_B);
        let archive = candidate(API, "archive", Availability::Archived, 2, COMMIT_B);
        let records = [checked, archive];
        let initial = current("generation-1");
        assert_eq!(
            list(API, &records, CandidateFilter::default(), None, 10)
                .unwrap()
                .candidates,
            [archive, checked]
        );
        assert_eq!(
            preview_switch(initial, &records, "check", "solo-owner", true),
            Err(CatalogError::CandidateUnavailable)
        );
        assert_eq!(
            preview_switch(initial, &records, "archive", "solo-owner", true),
            Err(CatalogError::CandidateUnavailable)
        );
    }
}
