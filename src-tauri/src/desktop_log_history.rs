//! The desktop Console's reverse log view. Forward automation cursors are independent.
use super::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopLogHistoryRequest {
    pub before: Option<String>,
    pub command_id: Option<String>,
    pub contains: Option<String>,
    pub max_entries: Option<usize>,
    pub max_bytes: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopLogHistoryPage {
    pub entries: Vec<LogEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older_cursor: Option<String>,
    pub has_older: bool,
    pub watermark: LogCursor,
    pub epoch: u64,
    pub earliest_sequence: u64,
    pub reset: bool,
    pub gap: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HistoryCursor {
    session: String,
    lab: String,
    filter: u64,
    epoch: u64,
    sequence: u64,
    earliest: u64,
}

impl HandyApplication {
    pub fn desktop_log_history(
        &self,
        lab: &str,
        request: DesktopLogHistoryRequest,
    ) -> Result<DesktopLogHistoryPage, AppError> {
        self.data.lock().unwrap().require_known_lab(lab)?;
        let max_entries = request.max_entries.unwrap_or(200);
        let max_bytes = request.max_bytes.unwrap_or(256 * 1024);
        if !(1..=1000).contains(&max_entries) || !(1024..=1024 * 1024).contains(&max_bytes) {
            return Err(AppError::new(
                "INVALID_LIMIT",
                "maxEntries must be 1..1000 and maxBytes 1024..1048576",
            ));
        }
        if request
            .contains
            .as_ref()
            .is_some_and(|text| text.len() > 4096)
        {
            return Err(AppError::new("INVALID_FILTER", "Search exceeds 4096 bytes"));
        }
        let contains = request
            .contains
            .filter(|text| !text.is_empty())
            .map(|text| text.to_lowercase());
        let mut filter = DefaultHasher::new();
        (&request.command_id, &contains).hash(&mut filter);
        let filter = filter.finish();
        let before = request
            .before
            .map(|encoded| {
                let cursor: HistoryCursor = (encoded.len() <= 1024)
                    .then(|| serde_json::from_str(&encoded).ok())
                    .flatten()
                    .ok_or_else(invalid_cursor)?;
                if cursor.lab != lab
                    || cursor.filter != filter
                    || cursor.epoch == 0
                    || cursor.earliest < cursor.epoch
                    || cursor.sequence < cursor.earliest
                {
                    return Err(invalid_cursor());
                }
                Ok(cursor)
            })
            .transpose()?;
        let session = &self.changes.session_id;
        let current_session = before.as_ref().filter(|cursor| &cursor.session == session);
        let snapshot = self.runtime.log_history_snapshot(
            lab,
            current_session.map(|cursor| (cursor.epoch, cursor.sequence)),
            request.command_id.as_deref(),
            contains.as_deref(),
            max_entries,
            max_bytes,
        );
        let current_epoch = current_session.filter(|cursor| cursor.epoch == snapshot.epoch);
        if current_epoch.is_some_and(|cursor| cursor.sequence > snapshot.watermark) {
            return Err(invalid_cursor());
        }
        let candidate_count = snapshot.entries.len();
        let mut page = DesktopLogHistoryPage {
            entries: Vec::new(),
            older_cursor: None,
            has_older: false,
            watermark: LogCursor {
                session_id: session.clone(),
                lab_id: (lab != DEFAULT_LAB_ID).then(|| lab.to_owned()),
                sequence: snapshot.watermark,
            },
            epoch: snapshot.epoch,
            earliest_sequence: snapshot.earliest_sequence,
            reset: before.is_some() && current_epoch.is_none(),
            gap: current_epoch.is_some_and(|cursor| cursor.earliest < snapshot.earliest_sequence),
        };
        let mut entries_bytes = 0;
        for entry in snapshot.entries {
            entries_bytes += serde_json::to_vec(&entry).unwrap().len() + 1;
            if !page.entries.is_empty() && entries_bytes > max_bytes {
                break;
            }
            page.entries.push(entry);
        }
        loop {
            page.has_older = snapshot.has_older || page.entries.len() < candidate_count;
            page.older_cursor = page.entries.last().filter(|_| page.has_older).map(|entry| {
                serde_json::to_string(&HistoryCursor {
                    session: session.clone(),
                    lab: lab.to_owned(),
                    filter,
                    epoch: page.epoch,
                    sequence: entry.sequence,
                    earliest: page.earliest_sequence,
                })
                .unwrap()
            });
            if history_page_bytes(&page) <= max_bytes {
                page.entries.reverse();
                return Ok(page);
            }
            if page.entries.len() <= 1 {
                break;
            }
            page.entries.pop();
        }
        if !page.entries.is_empty() && truncate_history_entry(&mut page, max_bytes) {
            return Ok(page);
        }
        Err(AppError::new(
            "LOG_BUDGET_TOO_SMALL",
            "maxBytes cannot fit this log page's metadata",
        ))
    }
}

fn invalid_cursor() -> AppError {
    AppError::new(
        "INVALID_CURSOR",
        "Invalid desktop log cursor for this lab or filter",
    )
}

fn history_page_bytes(page: &DesktopLogHistoryPage) -> usize {
    serde_json::to_vec(page).unwrap().len()
}

fn truncate_history_entry(page: &mut DesktopLogHistoryPage, max_bytes: usize) -> bool {
    const MARKER: &str = " [entry truncated for response]";
    let original = std::mem::replace(&mut page.entries[0].text, MARKER.into());
    if history_page_bytes(page) > max_bytes {
        return false;
    }
    let mut boundaries: Vec<_> = original.char_indices().map(|(index, _)| index).collect();
    boundaries.push(original.len());
    let mut low = 0;
    let mut high = boundaries.len() - 1;
    while low < high {
        let middle = low + (high - low + 1) / 2;
        page.entries[0].text = format!("{}{MARKER}", &original[..boundaries[middle]]);
        if history_page_bytes(page) <= max_bytes {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    page.entries[0].text = format!("{}{MARKER}", &original[..boundaries[low]]);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn desktop_history_pages_older_matches_and_resets_after_scoped_clear() {
        let directory = std::env::temp_dir().join(format!("hl-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        app.register_fixture_lab("other");
        let empty = app
            .desktop_log_history(DEFAULT_LAB_ID, DesktopLogHistoryRequest::default())
            .unwrap();
        assert!(empty.entries.is_empty() && !empty.has_older);
        assert_eq!(empty.watermark.sequence, 0);

        for (lab, service, text) in [
            (DEFAULT_LAB_ID, "api", "ready old"),
            (DEFAULT_LAB_ID, "worker", "ready worker"),
            ("other", "api", "ready other"),
            (DEFAULT_LAB_ID, "api", "ignore"),
            (DEFAULT_LAB_ID, "api", "READY newest"),
        ] {
            app.runtime.seed_history_log(lab, service, text);
        }
        let request = |before: Option<String>| DesktopLogHistoryRequest {
            before,
            command_id: Some("api".into()),
            contains: Some("ready".into()),
            max_entries: Some(1),
            ..DesktopLogHistoryRequest::default()
        };
        let latest = app
            .desktop_log_history(DEFAULT_LAB_ID, request(None))
            .unwrap();
        assert_eq!(
            latest
                .entries
                .iter()
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>(),
            [5]
        );
        assert_eq!(latest.watermark.sequence, 5);
        assert!(latest.has_older && !latest.reset && !latest.gap);
        let before = latest.older_cursor.unwrap();

        app.runtime
            .seed_history_log(DEFAULT_LAB_ID, "api", "ready after paging began");
        let older = app
            .desktop_log_history(DEFAULT_LAB_ID, request(Some(before.clone())))
            .unwrap();
        assert_eq!(
            older
                .entries
                .iter()
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(older.watermark.sequence, 6);
        assert!(!older.has_older && older.older_cursor.is_none());
        assert_eq!(
            app.desktop_log_history("other", request(Some(before.clone())))
                .err()
                .unwrap()
                .code,
            "INVALID_CURSOR"
        );
        let mut wrong_filter = request(Some(before.clone()));
        wrong_filter.contains = Some("different".into());
        assert_eq!(
            app.desktop_log_history(DEFAULT_LAB_ID, wrong_filter)
                .err()
                .unwrap()
                .code,
            "INVALID_CURSOR"
        );

        app.clear_logs_for_lab(DEFAULT_LAB_ID).unwrap();
        app.runtime
            .seed_history_log(DEFAULT_LAB_ID, "api", "ready after clear");
        let reset = app
            .desktop_log_history(DEFAULT_LAB_ID, request(Some(before)))
            .unwrap();
        assert!(reset.reset && !reset.gap && !reset.has_older);
        assert!(reset.epoch > latest.epoch);
        assert_eq!(
            reset
                .entries
                .iter()
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>(),
            [7]
        );
        assert_eq!(reset.watermark.sequence, 7);
        crate::core_tests::close_profile(app, &directory).await;
    }

    #[tokio::test]
    async fn desktop_history_bounds_the_full_json_and_truncates_a_large_newest_entry() {
        let directory = std::env::temp_dir().join(format!("hl-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        app.runtime.seed_history_log(DEFAULT_LAB_ID, "api", "old");
        app.runtime
            .seed_history_log(DEFAULT_LAB_ID, "api", &"🟢\t\\\"".repeat(600));
        let newest = app
            .desktop_log_history(
                DEFAULT_LAB_ID,
                DesktopLogHistoryRequest {
                    max_bytes: Some(1024),
                    ..DesktopLogHistoryRequest::default()
                },
            )
            .unwrap();
        assert_eq!(newest.entries.len(), 1);
        assert_eq!(newest.entries[0].sequence, 2);
        assert!(newest.entries[0].text.contains("truncated"));
        assert!(serde_json::to_vec(&newest).unwrap().len() <= 1024);
        let older = app
            .desktop_log_history(
                DEFAULT_LAB_ID,
                DesktopLogHistoryRequest {
                    before: newest.older_cursor,
                    max_bytes: Some(1024),
                    ..DesktopLogHistoryRequest::default()
                },
            )
            .unwrap();
        assert_eq!(older.entries[0].sequence, 1);
        assert!(!older.has_older);
        crate::core_tests::close_profile(app, &directory).await;
    }

    #[tokio::test]
    async fn desktop_history_reports_eviction_but_another_labs_clear_preserves_its_cursor() {
        let directory = std::env::temp_dir().join(format!("hl-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        app.register_fixture_lab("other");
        app.runtime.seed_history_log("other", "api", "other lab");
        app.runtime.seed_history_log(DEFAULT_LAB_ID, "api", "first");
        app.runtime
            .seed_history_log(DEFAULT_LAB_ID, "api", "second");
        let next_page = |before| DesktopLogHistoryRequest {
            before,
            max_entries: Some(1),
            ..DesktopLogHistoryRequest::default()
        };
        let head = app
            .desktop_log_history(DEFAULT_LAB_ID, next_page(None))
            .unwrap();
        let cursor = head.older_cursor;
        app.clear_logs_for_lab("other").unwrap();
        let older = app
            .desktop_log_history(DEFAULT_LAB_ID, next_page(cursor.clone()))
            .unwrap();
        assert_eq!(older.entries[0].sequence, 2);
        assert!(!older.reset && !older.gap);
        assert_eq!(older.epoch, head.epoch);

        // Exercise the real, shared 32 MiB ring's capacity loss using the other lab.
        let line = "a".repeat(64 * 1024);
        for _ in 0..520 {
            app.runtime.seed_history_log("other", "api", &line);
        }
        let evicted = app
            .desktop_log_history(DEFAULT_LAB_ID, next_page(cursor))
            .unwrap();
        assert!(evicted.entries.is_empty() && !evicted.has_older);
        assert!(evicted.gap && !evicted.reset);
        assert!(evicted.earliest_sequence > 3);
        assert_eq!(evicted.epoch, head.epoch);
        crate::core_tests::close_profile(app, &directory).await;
    }
}
