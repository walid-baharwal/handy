//! Compact automation projections and filter-bound pagination.

use crate::application::{service_name_filter, AppError, HandyApplication, ReuseFacts, Snapshot};
use crate::instance::DEFAULT_LAB_ID;
use crate::model::{TargetKind, TargetRef};
use crate::receipt_store::{HistoryCursor, HistoryFilter};
use crate::runtime::{LogEntry, RuntimeManager};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

fn invalid(message: &str) -> AppError {
    AppError::new("INVALID_ARGUMENTS", message)
}

fn cursor_error() -> AppError {
    AppError::new("INVALID_CURSOR", "The cursor does not match this query")
}

fn validate_keys(arguments: &Value, allowed: &[&str]) -> Result<(), AppError> {
    let object = arguments
        .as_object()
        .ok_or_else(|| invalid("Expected an options object"))?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Unsupported query option"));
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value).map_err(|_| invalid("Invalid query options"))
}

fn fingerprint(value: impl Hash) -> u64 {
    // Cursors are scoped to one runtime session and need no cross-version hash stability.
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    hash.finish()
}

fn verify_id(id: &str) -> Result<(), AppError> {
    if crate::security::safe_routing_id(id) {
        Ok(())
    } else {
        Err(AppError::new(
            "UNSAFE_IDENTIFIER",
            "A saved identifier requires repair in Handy before automation",
        ))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRequest {
    limit: Option<usize>,
    cursor: Option<String>,
    project_id: Option<String>,
    recipe_id: Option<String>,
    service_id: Option<String>,
    name: Option<String>,
    status: Option<String>,
    health: Option<String>,
    managed: Option<bool>,
    fields: Option<Vec<String>>,
    state: Option<String>,
    target: Option<String>,
    initiator: Option<String>,
}

const PAGE: &[&str] = &["compact", "limit", "cursor", "labId"];
const SERVICES: &[&str] = &[
    "compact",
    "labId",
    "limit",
    "cursor",
    "projectId",
    "recipeId",
    "serviceId",
    "name",
    "status",
    "health",
    "managed",
    "fields",
];
const HISTORY: &[&str] = &["limit", "cursor", "state", "target", "initiator", "labId"];
const FIELDS: &[&str] = &[
    "id",
    "instanceId",
    "commandId",
    "name",
    "projectId",
    "status",
    "health",
    "managed",
    "ownership",
    "labId",
    "reuseAction",
];

fn scope(arguments: &Value, tool: &str) -> u64 {
    let mut query = arguments.clone();
    let query = query.as_object_mut().unwrap();
    for key in ["compact", "limit", "cursor", "maxEntries", "maxBytes"] {
        query.remove(key);
    }
    fingerprint((tool, Value::Object(query.clone()).to_string()))
}

struct PageCursor<'a> {
    session: &'a str,
    config_revision: u64,
    last: &'a str,
}

fn decode_cursor(cursor: Option<&str>, scope: u64) -> Result<Option<PageCursor<'_>>, AppError> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let mut cursor = cursor.splitn(5, ':');
    if cursor.next() != Some("1") {
        return Err(cursor_error());
    }
    let session = cursor.next().ok_or_else(cursor_error)?;
    let config_revision = cursor
        .next()
        .and_then(|text| text.parse().ok())
        .ok_or_else(cursor_error)?;
    let bound = cursor
        .next()
        .and_then(|text| u64::from_str_radix(text, 16).ok())
        .ok_or_else(cursor_error)?;
    let last = cursor
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(cursor_error)?;
    if bound != scope {
        return Err(cursor_error());
    }
    Ok(Some(PageCursor {
        session,
        config_revision,
        last,
    }))
}

fn cursor(session: &str, config_revision: u64, scope: u64, last: &str) -> String {
    format!("1:{session}:{config_revision}:{scope:016x}:{last}")
}

fn wrap(snapshot: &Snapshot, data: Value) -> Value {
    json!({"sessionId":snapshot.session_id,"revision":snapshot.revision,"data":data})
}

fn status(snapshot: &Snapshot) -> Value {
    let mut lifecycle = BTreeMap::<String, usize>::from_iter(
        [
            "stopped",
            "starting",
            "running",
            "stopping",
            "completed",
            "failed",
        ]
        .into_iter()
        .map(|state| (state.to_owned(), 0)),
    );
    let mut health = BTreeMap::<&str, usize>::new();
    for entry in &snapshot.runtime {
        let state = if entry.status_unknown {
            json!("unknown")
        } else {
            json!(entry.status)
        };
        if let Some(state) = state.as_str() {
            *lifecycle.entry(state.to_owned()).or_default() += 1;
        }
        *health.entry(&entry.health).or_default() += 1;
    }
    let acquisitions = snapshot
        .activations
        .iter()
        .filter(|activation| {
            activation
                .current_instance_ids
                .as_ref()
                .is_some_and(|instances| !instances.is_empty())
        })
        .count();
    wrap(
        snapshot,
        json!({
            "configRevision": snapshot.config_revision, "lifecycle": lifecycle, "health": health,
            "activeAcquisitions": acquisitions,
        }),
    )
}

fn services(
    snapshot: &Snapshot,
    request: &ListRequest,
    catalog: &BTreeMap<String, ReuseFacts>,
    runtime: &RuntimeManager,
) -> Result<Vec<Value>, AppError> {
    let name_filter = request
        .name
        .as_deref()
        .map(service_name_filter)
        .transpose()?;
    if request.fields.as_ref().is_some_and(|fields| {
        fields.is_empty() || fields.iter().any(|field| !FIELDS.contains(&field.as_str()))
    }) {
        return Err(invalid("Unsupported service field"));
    }
    if request.status.as_deref().is_some_and(|status| {
        !matches!(
            status,
            "stopped" | "starting" | "running" | "stopping" | "completed" | "failed" | "unknown"
        )
    }) {
        return Err(invalid("Unsupported service status"));
    }
    let project = request.project_id.as_deref();
    let recipe = request.recipe_id.as_deref();
    let service = request.service_id.as_deref();
    for (id, exists) in [
        (
            project,
            project.is_none_or(|id| snapshot.config.projects.contains_key(id)),
        ),
        (
            recipe,
            recipe.is_none_or(|id| snapshot.config.groups.contains_key(id)),
        ),
        (
            service,
            service.is_none_or(|id| snapshot.config.commands.contains_key(id)),
        ),
    ] {
        if let Some(id) = id {
            verify_id(id)?;
        }
        if !exists {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "A requested exact ID does not exist",
            ));
        }
    }
    let members = recipe
        .map(|id| {
            snapshot.config.resolve(&TargetRef {
                kind: TargetKind::Group,
                id: id.into(),
            })
        })
        .transpose()
        .map_err(|_| invalid("Could not resolve recipe membership"))?;
    let mut entries = Vec::new();
    for entry in &snapshot.runtime {
        let id = &entry.command_id;
        let Some(definition) = snapshot.config.commands.get(id) else {
            continue;
        };
        let Some(facts) = catalog.get(id) else {
            continue;
        };
        let public_name = runtime.environment.redact(&definition.name);
        if name_filter
            .as_ref()
            .is_some_and(|query| !public_name.to_lowercase().contains(query))
        {
            continue;
        }
        if project.is_some_and(|project| project != definition.project_id)
            || service.is_some_and(|service| service != id)
            || members
                .as_ref()
                .is_some_and(|members| !members.contains(id))
            || request
                .health
                .as_ref()
                .is_some_and(|health| health != &entry.health)
            || request
                .managed
                .is_some_and(|managed| managed != entry.managed)
        {
            continue;
        }
        let state = if entry.status_unknown {
            json!("unknown")
        } else {
            json!(entry.status)
        };
        if request
            .status
            .as_ref()
            .is_some_and(|status| state != *status)
        {
            continue;
        }
        let mut item = json!({
            "id": id, "commandId": id, "instanceId": entry.instance_id, "name": public_name,
            "labId": entry.lab_id, "projectId": definition.project_id,
            "status": state, "health": entry.health, "managed": entry.managed,
            "ownership": {"managed":entry.managed,"acquisitions":facts.ownership_count},
            "reuseAction": facts.action,
        });
        item.as_object_mut().unwrap().retain(|field, _| {
            matches!(field.as_str(), "id" | "instanceId" | "commandId" | "status")
                || request.fields.as_ref().map_or(
                    matches!(
                        field.as_str(),
                        "labId" | "name" | "health" | "ownership" | "reuseAction"
                    ),
                    |fields| fields.contains(field),
                )
        });
        entries.push(item);
    }
    Ok(entries)
}

pub(super) fn read(
    app: &HandyApplication,
    tool: &str,
    arguments: Value,
) -> Result<Value, AppError> {
    if tool == "handy_logs" {
        return logs(app, arguments);
    }
    validate_keys(
        &arguments,
        match tool {
            "handy_health" | "handy_snapshot" => &["compact", "labId"],
            "handy_list_services" => SERVICES,
            "handy_list_operations" => HISTORY,
            _ => PAGE,
        },
    )?;
    let lab = match arguments.get("labId") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| invalid("labId must be a string"))?,
        None => DEFAULT_LAB_ID,
    }
    .to_owned();
    let scope = scope(&arguments, tool);
    let request: ListRequest = decode(arguments)?;
    let limit = request.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(invalid("List limit must be between 1 and 200"));
    }
    let previous = decode_cursor(request.cursor.as_deref(), scope)?;
    if tool == "handy_list_operations" {
        let session_reset = previous
            .as_ref()
            .is_some_and(|cursor| cursor.session != app.changes.session_id);
        let after = previous
            .filter(|_| !session_reset)
            .map(|cursor| {
                let point = serde_json::from_str::<HistoryCursor>(cursor.last)
                    .map_err(|_| cursor_error())?;
                Ok::<_, AppError>((point, cursor.config_revision))
            })
            .transpose()?;
        let (page, change, config_revision, config_reset) = app.operation_history_view(
            &lab,
            after.as_ref().map(|(point, revision)| (point, *revision)),
            limit,
            &HistoryFilter {
                state: request.state,
                target: request.target,
                initiator: request.initiator,
            },
        )?;
        let next = page.next_cursor.map(|next| {
            cursor(
                &change.session_id,
                config_revision,
                scope,
                &serde_json::to_string(&next).unwrap(),
            )
        });
        return Ok(json!({
            "sessionId":change.session_id,"revision":change.revision,
            "data":{"operations":page.operations,"nextCursor":next,"reset":session_reset || config_reset}
        }));
    }
    let (snapshot, catalog) = if tool == "handy_list_services" {
        app.service_discovery_for_lab(&lab)?
    } else {
        (app.compact_snapshot_for_lab(&lab)?, BTreeMap::new())
    };
    if tool == "handy_health" {
        return Ok(status(&snapshot));
    }
    if tool == "handy_snapshot" {
        return serde_json::to_value(snapshot)
            .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not encode the compact snapshot"));
    }
    let reset = previous.as_ref().is_some_and(|cursor| {
        cursor.session != snapshot.session_id || cursor.config_revision != snapshot.config_revision
    });
    let last = previous.filter(|_| !reset).map(|cursor| cursor.last);
    let (key, mut items): (_, Vec<Value>) = match tool {
        "handy_list_projects" => (
            "projects",
            snapshot
                .config
                .projects
                .values()
                .map(|entry| json!({"id":entry.id,"name":entry.name}))
                .collect(),
        ),
        "handy_list_recipes" => (
            "recipes",
            snapshot
                .config
                .groups
                .values()
                .map(|entry| json!({"id":entry.id,"name":entry.name}))
                .collect(),
        ),
        "handy_list_services" => (
            "services",
            services(&snapshot, &request, &catalog, &app.runtime)?,
        ),
        "handy_list_activations" => (
            "activations",
            snapshot
                .activations
                .iter()
                .filter(|activation| {
                    !matches!(activation.state.as_str(), "stopped" | "interrupted")
                })
                .map(|activation| json!(activation))
                .collect(),
        ),
        _ => return Err(invalid("Unsupported compact view")),
    };
    let id = |value: &Value| value["id"].as_str().unwrap().to_owned();
    items.sort_by_key(&id);
    if let Some(last) = last {
        items.retain(|item| id(item).as_str() > last);
    }
    let has_more = items.len() > limit;
    items.truncate(limit);
    let next = has_more.then(|| {
        cursor(
            &snapshot.session_id,
            snapshot.config_revision,
            scope,
            &id(items.last().unwrap()),
        )
    });
    Ok(wrap(
        &snapshot,
        json!({key:items,"nextCursor":next,"reset":reset}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogQuery {
    lab_id: Option<String>,
    command_id: Option<String>,
    stream: Option<String>,
    since: Option<String>,
    contains: Option<String>,
    cursor: Option<String>,
    max_entries: Option<usize>,
    max_bytes: Option<usize>,
}

fn since_anchor(argument: Option<&str>) -> Result<u64, AppError> {
    let Some(argument) = argument else {
        return Ok(0);
    };
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(argument) {
        return Ok(u64::try_from(date.timestamp_millis()).unwrap_or_default());
    }
    let units = [
        ("ms", 1u64),
        ("s", 1_000),
        ("m", 60_000),
        ("h", 3_600_000),
        ("d", 86_400_000),
    ];
    let duration = units
        .into_iter()
        .find_map(|(suffix, millis)| {
            argument
                .strip_suffix(suffix)?
                .parse::<u64>()
                .ok()?
                .checked_mul(millis)
        })
        .ok_or_else(|| invalid("since must be RFC 3339 or a relative duration such as 5m"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    Ok(now.saturating_sub(duration))
}

fn matches_log(entry: &LogEntry, query: &LogQuery, since: u64) -> bool {
    entry.timestamp >= since
        && query
            .command_id
            .as_ref()
            .is_none_or(|id| id == &entry.command_id)
        && query
            .stream
            .as_ref()
            .is_none_or(|stream| json!(entry.stream) == *stream)
        && query
            .contains
            .as_ref()
            .is_none_or(|text| entry.text.contains(text))
}

fn logs(app: &HandyApplication, arguments: Value) -> Result<Value, AppError> {
    validate_keys(
        &arguments,
        &[
            "compact",
            "labId",
            "commandId",
            "stream",
            "since",
            "contains",
            "cursor",
            "maxEntries",
            "maxBytes",
        ],
    )?;
    let scope = scope(&arguments, "handy_logs");
    let query: LogQuery = decode(arguments)?;
    let session = &app.changes.session_id;
    let max_entries = query.max_entries.unwrap_or(50);
    let max_bytes = query.max_bytes.unwrap_or(16_384);
    if !(1..=1000).contains(&max_entries) || !(1024..=1_048_576).contains(&max_bytes) {
        return Err(invalid(
            "Log limits must be 1–1,000 entries and 1 KiB–1 MiB",
        ));
    }
    if query
        .stream
        .as_deref()
        .is_some_and(|stream| !matches!(stream, "stdout" | "stderr" | "system"))
    {
        return Err(invalid("Unsupported log stream"));
    }
    if let Some(id) = &query.command_id {
        verify_id(id)?;
    }
    let (reset, after, since) = if let Some(cursor) = query.cursor.as_deref() {
        let components: Vec<_> = cursor.split(':').collect();
        let ["1", old_session, sequence, anchor, bound] = components.as_slice() else {
            return Err(cursor_error());
        };
        if u64::from_str_radix(bound, 16).ok() != Some(scope) {
            return Err(cursor_error());
        }
        let sequence = sequence.parse().map_err(|_| cursor_error())?;
        let anchor = anchor.parse().map_err(|_| cursor_error())?;
        let reset = *old_session != session;
        (reset, if reset { 0 } else { sequence }, anchor)
    } else {
        (false, 0, since_anchor(query.since.as_deref())?)
    };
    if after >= app.runtime.next_log_sequence() {
        return Err(cursor_error());
    }
    let lab = query.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
    app.validate_runtime_lab(lab)?;
    let (mut matching, earliest, end) = app.runtime.log_read_snapshot_lab(lab, after);
    matching.retain(|entry| matches_log(entry, &query, since));
    let snapshot = (matching, earliest, end);
    let mut low = 0usize;
    let mut high = max_bytes;
    let mut budget = max_bytes;
    let mut best = None;
    while low <= high {
        let (entries, _, earliest, more, gap) =
            RuntimeManager::read_log_snapshot(&snapshot, after, None, max_entries, budget);
        let next = snapshot
            .0
            .get(entries.len())
            .map_or(end, |entry| entry.sequence.saturating_sub(1));
        let cursor = format!("1:{session}:{next}:{since}:{scope:016x}");
        let page = json!({
            "entries":entries,"cursor":cursor,"earliestSequence":earliest,"hasMore":more,
            "gap":gap,"reset":reset,
        });
        if serde_json::to_vec(&page).unwrap().len() <= max_bytes {
            let progress = !more || !entries.is_empty() || next > after;
            if progress {
                best = Some(page);
            }
            if budget == max_bytes {
                break;
            }
            low = budget + 1;
        } else if budget == 0 {
            break;
        } else {
            high = budget - 1;
        }
        budget = low + (high.saturating_sub(low)) / 2;
    }
    let data = best.ok_or_else(|| {
        AppError::new(
            "LOG_BUDGET_TOO_SMALL",
            "The byte budget cannot fit the next entry",
        )
    })?;
    Ok(json!({"sessionId":session,"data":data}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::Activation;
    use crate::model::Config;

    #[test]
    fn status_counts_only_acquisitions_of_current_generations() {
        let activation = |id: &str, instances: Vec<String>| {
            let mut value: Activation = serde_json::from_value(json!({
                "id": id,
                "actor": {"kind": "mcp", "sessionId": "actor"},
                "target": {"kind": "command", "id": "api"},
                "state": "active",
                "serviceIds": ["api"],
                "instanceIds": ["7:defaultapi"],
            }))
            .unwrap();
            value.current_instance_ids = Some(instances);
            value
        };
        let snapshot = Snapshot {
            reuse_facts: Default::default(),
            session_id: "session".into(),
            lab_id: DEFAULT_LAB_ID.into(),
            revision: 1,
            config_revision: 1,
            config: Config::empty(),
            runtime: Vec::new(),
            activations: vec![
                activation("stale-claim", Vec::new()),
                activation("current-claim", vec!["7:defaultapi".into()]),
            ],
            operations: Vec::new(),
            pending_trust_service_ids: Vec::new(),
            unresolved_service_ids: Vec::new(),
            startup_warning: None,
        };
        assert_eq!(status(&snapshot)["data"]["activeAcquisitions"], 1);
    }
}

pub(super) fn validate_resource_fields(fields: Option<&[String]>) -> Result<(), AppError> {
    if let Some(fields) = fields {
        let unique: BTreeSet<_> = fields.iter().collect();
        if fields.is_empty()
            || fields.len() > 24
            || fields.len() != unique.len()
            || fields
                .iter()
                .any(|field| field.is_empty() || field.len() > 64)
        {
            return Err(invalid(
                "Provide up to 24 distinct top-level resource fields",
            ));
        }
    }
    Ok(())
}

pub(super) fn resource_reply(
    app: &HandyApplication,
    mut payload: Value,
    fields: Option<&[String]>,
) -> Result<Value, AppError> {
    let session = payload
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or(&app.changes.session_id)
        .to_owned();
    if let Some(fields) = fields {
        let object = payload
            .as_object_mut()
            .ok_or_else(|| invalid("This resource view does not expose selectable fields"))?;
        if fields.iter().any(|field| !object.contains_key(field)) {
            return Err(invalid("Unsupported top-level resource field"));
        }
        object.retain(|field, _| {
            fields.contains(field)
                || matches!(
                    field.as_str(),
                    "labId" | "sessionId" | "configRevision" | "policyRevision" | "runtimeRevision"
                )
        });
    }
    let mut result = json!({"sessionId": session, "data": payload});
    app.runtime.environment.project_agent(&mut result);
    Ok(result)
}

#[cfg(test)]
mod reuse_discovery_tests {
    use super::*;
    use crate::lab_isolation::lab_records::LabCreateRequest;
    use crate::model::{HandyCommand, Project};
    use crate::security::Environment;
    use std::sync::Arc;
    use uuid::Uuid;

    #[tokio::test]
    async fn empty_lab_discovers_saved_services_by_redacted_name_with_bounded_queries() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let env = Arc::new(Environment::from_values(BTreeMap::from([(
            "HANDY_DISCOVERY_SECRET".into(),
            "fixture-discovery-private-value".into(),
        )])));
        let app = HandyApplication::with_environment(directory.clone(), env).unwrap();
        app.save_project(
            Project {
                id: "fixture-project".into(),
                name: "Fixture project".into(),
                base_dir: directory.to_string_lossy().into_owned(),
                command_ids: Vec::new(),
            },
            vec![HandyCommand {
                id: "saved-api".into(),
                project_id: "fixture-project".into(),
                name: "Saved API fixture-discovery-private-value".into(),
                command: "must not execute".into(),
                cwd: ".".into(),
                stop_command: None,
                status_command: None,
            }],
            app.snapshot().config_revision,
        )
        .unwrap();
        let empty_lab = app
            .create_lab(LabCreateRequest {
                name: "Unused fixture lab".into(),
                expected_session_id: app.changes.session_id.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap();

        let list = |name: &str| {
            read(
                &app,
                "handy_list_services",
                json!({
                    "labId": empty_lab.lab_id,
                    "name": name,
                }),
            )
        };
        let response = list("  savED api  ").unwrap();
        let rows = response["data"]["services"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "saved-api");
        assert_eq!(
            rows[0]["instanceId"],
            crate::instance::InstanceKey::new(&empty_lab.lab_id, "saved-api").encoded()
        );
        assert_eq!(rows[0]["name"], "Saved API [redacted]");
        assert_eq!(rows[0]["labId"], empty_lab.lab_id);
        assert_eq!(rows[0]["status"], "stopped");
        assert_eq!(rows[0]["reuseAction"], "previewStart");
        assert_eq!(rows[0]["ownership"]["acquisitions"], 0);
        assert!(
            list("fixture-discovery-private-value").unwrap()["data"]["services"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            list(&"x".repeat(257)).unwrap_err().code,
            "INVALID_ARGUMENTS"
        );
        assert_eq!(
            list("newline\nquery").unwrap_err().code,
            "INVALID_ARGUMENTS"
        );
        crate::core_tests::close_profile(app, &directory).await;
    }
}
