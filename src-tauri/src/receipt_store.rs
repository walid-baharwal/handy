use crate::application::{Activation, AppError, Operation};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Params, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const FORMAT_VERSION: u32 = 2;
const DATABASE_NAME: &str = "operations.v2.sqlite3";
const ACTIVE: &str = "state IN ('queued','running')";
const TERMINAL: &str = "state NOT IN ('queued','running')";

#[derive(Default, Deserialize)]
struct LegacyJournal {
    operations: BTreeMap<String, Operation>,
    activations: BTreeMap<String, Activation>,
}

impl LegacyJournal {
    fn recover(&mut self) {
        for operation in self
            .operations
            .values_mut()
            .filter(|op| is_active(&op.state))
        {
            interrupt(operation);
        }
        for activation in self.activations.values_mut() {
            activation.state = "interrupted".into();
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MigrationMarker {
    receipt_store_version: u32,
    database_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HistoryCursor {
    pub(crate) created_at: u64,
    pub(crate) operation_id: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HistoryFilter {
    pub(crate) state: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) initiator: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryPage {
    pub(crate) operations: Vec<Operation>,
    pub(crate) next_cursor: Option<HistoryCursor>,
}

pub(crate) struct ReceiptStore {
    db: Connection,
}

impl ReceiptStore {
    /// Open only while holding the application profile's exclusive owner lock.
    pub(crate) fn open(directory: &Path) -> Result<Self, String> {
        let paths = MigrationPaths::new(directory);
        let original = read_optional(&paths.legacy)?;
        if let Some(bytes) = &original {
            let document: serde_json::Value = serde_json::from_slice(bytes)
                .map_err(|_| "Operation receipts are unreadable; refusing to forget retry keys")?;
            if document.get("receiptStoreVersion").is_some() {
                let marker: MigrationMarker = serde_json::from_value(document)
                    .map_err(|_| "The receipt migration marker is unreadable")?;
                return Self::open_published(&paths.database, &marker);
            }
        }

        let mut legacy: LegacyJournal = match &original {
            Some(bytes) => serde_json::from_slice(bytes).map_err(|_| {
                "Legacy operation receipts are unreadable; refusing to forget retry keys"
            })?,
            None if paths.backup.exists() => {
                return Err("The receipt migration marker or legacy journal is missing".into());
            }
            None => LegacyJournal::default(),
        };
        legacy.recover();

        let existing = if paths.database.exists() {
            let existing = Self::connect(&paths.database)?;
            let metadata = existing.metadata()?;
            if metadata.published {
                return Err(
                    "The published receipt database has no matching migration marker".into(),
                );
            }
            if original.is_none()
                && (existing.operation_count()? != 0 || existing.activation_count()? != 0)
            {
                return Err(
                    "The legacy receipts needed to verify the staged migration are missing".into(),
                );
            }
            if existing.verify_import(&legacy, original.is_some())? {
                Some(metadata.database_id)
            } else {
                None
            }
        } else {
            None
        };

        let database_id = match existing {
            Some(database_id) => database_id,
            None => {
                remove_if_present(&paths.stage)?;
                remove_if_present(&paths.stage_rollback_journal)?;
                create_private_file(&paths.stage)?;
                let database_id = Uuid::new_v4().to_string();
                let mut staged = Self::connect(&paths.stage)?;
                staged.create_schema(&database_id, original.is_some())?;
                staged.import(&legacy)?;
                if !staged.verify_import(&legacy, original.is_some())? {
                    return Err(
                        "The staged receipt database did not match the original journal".into(),
                    );
                }
                drop(staged);
                replace_file(&paths.stage, &paths.database)?;
                database_id
            }
        };

        if let Some(bytes) = &original {
            paths.back_up(bytes)?;
        }
        let marker = MigrationMarker {
            receipt_store_version: FORMAT_VERSION,
            database_id,
        };
        crate::store::replace_private_json(&paths.legacy, &marker).map_err(|error| {
            if error.replaced {
                "Could not confirm receipt migration marker durability"
            } else {
                "Could not publish the receipt migration marker"
            }
        })?;
        Self::open_published(&paths.database, &marker)
    }

    fn open_published(path: &Path, marker: &MigrationMarker) -> Result<Self, String> {
        if marker.receipt_store_version != FORMAT_VERSION {
            return Err("This receipt migration needs a different Handy version".into());
        }
        let mut store = Self::connect(path)?;
        let metadata = store.metadata()?;
        if metadata.database_id != marker.database_id {
            return Err("The receipt database does not match the migration marker".into());
        }
        crate::store::sync_parent(path)
            .map_err(|_| "Could not confirm receipt migration durability")?;
        store.recover_startup(metadata.published)?;
        Ok(store)
    }

    fn connect(path: &Path) -> Result<Self, String> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| "Could not open the operation receipt database")?;
        // DELETE journaling requires EXTRA to sync the rollback journal's removal at commit.
        db.execute_batch("PRAGMA synchronous=EXTRA;")
            .map_err(|_| "Could not configure durable receipt writes")?;
        Ok(Self { db })
    }

    fn create_schema(&mut self, id: &str, legacy_source: bool) -> Result<(), String> {
        self.db
            .execute_batch(
                "PRAGMA journal_mode=DELETE;
            PRAGMA user_version=2;
            CREATE TABLE metadata (
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                database_id TEXT NOT NULL,
                legacy_source INTEGER NOT NULL,
                published INTEGER NOT NULL
            );
            CREATE TABLE operations (
                request_id TEXT PRIMARY KEY,
                operation_id TEXT NOT NULL UNIQUE,
                lab_id TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at BLOB NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX operations_lab ON operations (lab_id, request_id);
            CREATE INDEX operations_recent ON operations (lab_id, created_at DESC, operation_id DESC)
                WHERE state NOT IN ('queued','running');
            CREATE INDEX operations_by_state ON operations (lab_id, state, created_at DESC, operation_id DESC);
            CREATE INDEX operations_active ON operations (created_at, request_id)
                WHERE state IN ('queued','running');
            CREATE TABLE activations (
                id TEXT PRIMARY KEY,
                lab_id TEXT NOT NULL,
                state TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX activations_lab ON activations (lab_id, id);
            CREATE INDEX activations_current ON activations (id)
                WHERE state NOT IN ('stopped','interrupted');",
            )
            .map_err(|_| "Could not initialize the staged receipt database")?;
        self.db
            .execute(
                "INSERT INTO metadata VALUES (1, ?1, ?2, 0)",
                params![id, legacy_source],
            )
            .map_err(|_| "Could not initialize receipt migration metadata")?;
        Ok(())
    }

    fn metadata(&self) -> Result<Metadata, String> {
        let version: u32 = self
            .db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|_| "Could not read receipt database version")?;
        if version != FORMAT_VERSION {
            return Err("Unsupported receipt database version".into());
        }
        self.db
            .query_row(
                "SELECT database_id, legacy_source, published FROM metadata WHERE singleton = 1",
                [],
                |row| {
                    Ok(Metadata {
                        database_id: row.get(0)?,
                        legacy_source: row.get(1)?,
                        published: row.get(2)?,
                    })
                },
            )
            .map_err(|_| "The receipt database metadata is unreadable".into())
    }

    fn import(&mut self, legacy: &LegacyJournal) -> Result<(), String> {
        let tx = self.transaction()?;
        for (key, operation) in &legacy.operations {
            if *key != operation.request_id {
                return Err("A legacy receipt does not match its request key".into());
            }
            insert_operation(&tx, operation)?;
        }
        for (key, activation) in &legacy.activations {
            if *key != activation.id {
                return Err("A legacy activation does not match its key".into());
            }
            insert_activation(&tx, activation)?;
        }
        commit(tx)
    }

    fn verify_import(&self, legacy: &LegacyJournal, legacy_source: bool) -> Result<bool, String> {
        if self.metadata()?.legacy_source != legacy_source
            || self.operation_count()? != legacy.operations.len()
            || self.activation_count()? != legacy.activations.len()
        {
            return Ok(false);
        }
        let check: String = self
            .db
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_err(|_| "Could not verify the staged receipt database")?;
        if check != "ok" {
            return Ok(false);
        }
        for (key, operation) in &legacy.operations {
            let expected = encode(operation)?;
            if self.operation_payload("request_id", key)?.as_deref() != Some(&expected)
                || self
                    .operation_payload("operation_id", &operation.id)?
                    .as_deref()
                    != Some(&expected)
            {
                return Ok(false);
            }
        }
        for (key, activation) in &legacy.activations {
            if self.activation_payload(key)?.as_deref() != Some(&encode(activation)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn recover_startup(&mut self, published: bool) -> Result<(), String> {
        let mut operations = self.active_operations()?;
        let mut activations = self.current_activations()?;
        if operations.is_empty() && activations.is_empty() && published {
            return Ok(());
        }
        let tx = self.transaction()?;
        for operation in &mut operations {
            interrupt(operation);
            update_operation(&tx, operation)?;
        }
        for activation in &mut activations {
            activation.state = "interrupted".into();
            update_activation(&tx, activation)?;
        }
        if !published {
            tx.execute("UPDATE metadata SET published = 1 WHERE singleton = 1", [])
                .map_err(|_| "Could not finalize the receipt migration")?;
        }
        commit(tx)
    }

    pub(crate) fn accept(
        &mut self,
        operation: &Operation,
        activation: Option<&Activation>,
    ) -> Result<(), String> {
        let tx = self.transaction()?;
        insert_operation(&tx, operation)?;
        if let Some(activation) = activation {
            insert_activation(&tx, activation)?;
        }
        commit(tx)
    }

    pub(crate) fn checkpoint(
        &mut self,
        operation: &Operation,
        activation: Option<&Activation>,
    ) -> Result<(), String> {
        let tx = self.transaction()?;
        update_operation(&tx, operation)?;
        if let Some(activation) = activation {
            update_activation(&tx, activation)?;
        }
        commit(tx)
    }

    pub(crate) fn checkpoints<'a>(
        &mut self,
        operations: impl IntoIterator<Item = &'a Operation>,
        activations: impl IntoIterator<Item = &'a Activation>,
    ) -> Result<(), String> {
        let tx = self.transaction()?;
        for operation in operations {
            update_operation(&tx, operation)?;
        }
        for activation in activations {
            update_activation(&tx, activation)?;
        }
        commit(tx)
    }

    #[cfg(test)]
    pub(crate) fn forbid_writes(&self, forbidden: bool) {
        self.db
            .pragma_update(None, "query_only", forbidden)
            .unwrap();
    }

    fn transaction(&mut self) -> Result<rusqlite::Transaction<'_>, String> {
        self.db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| "Could not begin a receipt transaction".into())
    }

    pub(crate) fn operation(&self, id: &str) -> Result<Option<Operation>, String> {
        if let Some(operation) = self.operation_by_request(id)? {
            return Ok(Some(operation));
        }
        self.operation_payload("operation_id", id)?
            .as_deref()
            .map(decode)
            .transpose()
    }

    pub(crate) fn operation_by_request(&self, id: &str) -> Result<Option<Operation>, String> {
        self.operation_payload("request_id", id)?
            .as_deref()
            .map(decode)
            .transpose()
    }

    fn operation_payload(&self, key: &str, id: &str) -> Result<Option<String>, String> {
        let sql = match key {
            "request_id" => "SELECT payload FROM operations WHERE request_id = ?1",
            _ => "SELECT payload FROM operations WHERE operation_id = ?1",
        };
        self.db
            .prepare_cached(sql)
            .and_then(|mut statement| statement.query_row([id], |row| row.get(0)).optional())
            .map_err(|_| "Could not read an operation receipt".into())
    }

    /// Only successful, scoped Build receipts grant exact build provenance.
    /// A precise lookup bypasses catalog pagination for an older configured pin.
    pub(crate) fn local_build_receipts(
        &self,
        lab_id: &str,
        service_id: &str,
        exact: Option<(&str, &str, &str, &str)>,
    ) -> Result<Vec<Operation>, String> {
        let (image, revision, recipe, platform) = match exact {
            Some((image, revision, recipe, platform)) => {
                (Some(image), Some(revision), Some(recipe), Some(platform))
            }
            None => (None, None, None, None),
        };
        let limit = if exact.is_some() { 1_i64 } else { 200_i64 };
        let arguments: &[(&str, &dyn rusqlite::ToSql)] = &[
            (":lab", &lab_id),
            (":service", &service_id),
            (":image", &image),
            (":revision", &revision),
            (":recipe", &recipe),
            (":platform", &platform),
            (":limit", &limit),
        ];
        self.select(
            "SELECT operations.payload FROM operations
             WHERE lab_id = :lab AND state = 'succeeded'
               AND json_extract(payload, '$.action') = 'build'
               AND json_extract(payload, '$.target.kind') = 'command'
               AND json_extract(payload, '$.target.id') = :service
               AND json_type(payload, '$.buildArtifact') = 'object'
               AND (:image IS NULL OR (
                   json_extract(payload, '$.buildArtifact.imageId') = :image
                   AND json_extract(payload, '$.buildArtifact.revision') = :revision
                   AND json_extract(payload, '$.buildArtifact.recipeDigest') = :recipe
                   AND json_extract(payload, '$.buildArtifact.platform') = :platform
               ))
             ORDER BY created_at DESC, operation_id DESC LIMIT :limit",
            arguments,
        )
    }

    pub(crate) fn activation(&self, id: &str) -> Result<Option<Activation>, String> {
        self.activation_payload(id)?
            .as_deref()
            .map(decode)
            .transpose()
    }

    fn activation_payload(&self, id: &str) -> Result<Option<String>, String> {
        self.db
            .prepare_cached("SELECT payload FROM activations WHERE id = ?1")
            .and_then(|mut statement| statement.query_row([id], |row| row.get(0)).optional())
            .map_err(|_| "Could not read an activation receipt".into())
    }

    pub(crate) fn active_operations(&self) -> Result<Vec<Operation>, String> {
        self.select(
            &format!(
                "SELECT payload FROM operations WHERE {ACTIVE} ORDER BY created_at, request_id"
            ),
            [],
        )
    }

    pub(crate) fn current_activations(&self) -> Result<Vec<Activation>, String> {
        self.select("SELECT payload FROM activations WHERE state NOT IN ('stopped','interrupted') ORDER BY id", [])
    }

    pub(crate) fn operations_for_lab(&self, lab: &str) -> Result<Vec<Operation>, String> {
        self.select(
            "SELECT payload FROM operations WHERE lab_id = ?1 ORDER BY request_id",
            [lab],
        )
    }

    pub(crate) fn activations_for_lab(&self, lab: &str) -> Result<Vec<Activation>, String> {
        self.select(
            "SELECT payload FROM activations WHERE lab_id = ?1 ORDER BY id",
            [lab],
        )
    }

    pub(crate) fn visit_lab_operations(
        &self,
        lab: &str,
        max_row_bytes: usize,
        visit: impl FnMut(&str, &str) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        self.visit_lab_rows(
            "SELECT request_id, CASE WHEN length(CAST(payload AS BLOB)) <= ?2 THEN payload END
                FROM operations WHERE lab_id = ?1 ORDER BY request_id",
            lab,
            max_row_bytes,
            visit,
        )
    }

    pub(crate) fn visit_lab_activations(
        &self,
        lab: &str,
        max_row_bytes: usize,
        visit: impl FnMut(&str, &str) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        self.visit_lab_rows(
            "SELECT id, CASE WHEN length(CAST(payload AS BLOB)) <= ?2 THEN payload END
                FROM activations WHERE lab_id = ?1 ORDER BY id",
            lab,
            max_row_bytes,
            visit,
        )
    }

    fn visit_lab_rows(
        &self,
        sql: &str,
        lab: &str,
        max_row_bytes: usize,
        mut visit: impl FnMut(&str, &str) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        let failure = || AppError::new("RECEIPT_READ_FAILED", "Could not stream receipt history");
        let row_limit = i64::try_from(max_row_bytes).unwrap_or(i64::MAX);
        let mut statement = self.db.prepare_cached(sql).map_err(|_| failure())?;
        let mut rows = statement
            .query(params![lab, row_limit])
            .map_err(|_| failure())?;
        while let Some(row) = rows.next().map_err(|_| failure())? {
            let key = row
                .get_ref(0)
                .map_err(|_| failure())?
                .as_str()
                .map_err(|_| failure())?;
            let payload = row.get_ref(1).map_err(|_| failure())?;
            if payload == rusqlite::types::ValueRef::Null {
                return Err(AppError::new(
                    "RESPONSE_TOO_LARGE",
                    "Use a compact view or paged history to retrieve this result",
                ));
            }
            visit(key, payload.as_str().map_err(|_| failure())?)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn history(&self, cursor: Option<&HistoryCursor>, limit: usize) -> Result<HistoryPage, String> {
        self.history_filtered(cursor, limit, &HistoryFilter::default())
    }

    #[cfg(test)]
    fn history_filtered(
        &self,
        cursor: Option<&HistoryCursor>,
        limit: usize,
        filter: &HistoryFilter,
    ) -> Result<HistoryPage, String> {
        self.history_for_lab(crate::instance::DEFAULT_LAB_ID, cursor, limit, filter)
    }

    pub(crate) fn history_for_lab(
        &self,
        lab: &str,
        cursor: Option<&HistoryCursor>,
        limit: usize,
        filter: &HistoryFilter,
    ) -> Result<HistoryPage, String> {
        if !(1..=200).contains(&limit) {
            return Err("Receipt history limit must be 1..200".into());
        }
        if filter.state.as_deref().is_some_and(|state| {
            !matches!(
                state,
                "queued" | "running" | "succeeded" | "partial" | "failed" | "interrupted"
            )
        }) {
            return Err("Unknown operation state filter".into());
        }
        let state_filter = if filter.state.is_some() {
            "state = :state"
        } else {
            TERMINAL
        };
        let cursor_filter = if cursor.is_some() {
            "AND (created_at, operation_id) < (:timestamp, :cursor)"
        } else {
            ""
        };
        let sql = format!(
            "SELECT operations.payload FROM operations WHERE lab_id = :lab AND {state_filter} {cursor_filter}
            AND (:target IS NULL OR coalesce(json_extract(operations.payload, '$.target.id'), (
                SELECT json_extract(activations.payload, '$.target.id') FROM activations
                    WHERE activations.id = json_extract(operations.payload, '$.activationId')
            )) = :target)
            AND (:initiator IS NULL OR json_extract(operations.payload, '$.actor.kind') = :initiator
                OR json_extract(operations.payload, '$.actor.sessionId') = :initiator)
            ORDER BY created_at DESC, operation_id DESC LIMIT :limit"
        );
        let query_limit = (limit + 1) as i64;
        let created_at = cursor.map(|cursor| cursor.created_at.to_be_bytes());
        let mut parameters: Vec<(&str, &dyn rusqlite::ToSql)> = vec![
            (":lab", &lab),
            (":target", &filter.target),
            (":initiator", &filter.initiator),
            (":limit", &query_limit),
        ];
        if filter.state.is_some() {
            parameters.push((":state", &filter.state));
        }
        if let (Some(cursor), Some(created_at)) = (cursor, &created_at) {
            parameters.push((":timestamp", created_at));
            parameters.push((":cursor", &cursor.operation_id));
        }
        let mut operations: Vec<Operation> = self.select(&sql, parameters.as_slice())?;
        let has_more = operations.len() > limit;
        operations.truncate(limit);
        let next_cursor = operations
            .last()
            .filter(|_| has_more)
            .map(|operation| HistoryCursor {
                created_at: operation.created_at,
                operation_id: operation.id.clone(),
            });
        Ok(HistoryPage {
            operations,
            next_cursor,
        })
    }

    fn select<T: DeserializeOwned>(
        &self,
        sql: &str,
        arguments: impl Params,
    ) -> Result<Vec<T>, String> {
        let mut statement = self
            .db
            .prepare_cached(sql)
            .map_err(|_| "Could not prepare receipt query")?;
        let rows = statement
            .query_map(arguments, |row| row.get::<_, String>(0))
            .map_err(|_| "Could not run receipt query")?;
        rows.map(|row| decode(&row.map_err(|_| "Could not read receipt row")?))
            .collect()
    }

    fn operation_count(&self) -> Result<usize, String> {
        self.count("SELECT count(*) FROM operations")
    }

    fn activation_count(&self) -> Result<usize, String> {
        self.count("SELECT count(*) FROM activations")
    }

    fn count(&self, query: &str) -> Result<usize, String> {
        let count: i64 = self
            .db
            .query_row(query, [], |row| row.get(0))
            .map_err(|_| "Could not count receipt rows")?;
        usize::try_from(count).map_err(|_| "The stored receipt count does not fit in memory".into())
    }
}

fn insert_operation(db: &Connection, operation: &Operation) -> Result<(), String> {
    db.execute(
        "INSERT INTO operations (request_id, operation_id, lab_id, state, created_at, payload) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![operation.request_id, operation.id, operation.lab_id, operation.state, operation.created_at.to_be_bytes().as_slice(), encode(operation)?],
    ).map_err(|_| "Could not insert the operation receipt")?;
    Ok(())
}

fn update_operation(db: &Connection, operation: &Operation) -> Result<(), String> {
    let count = db.execute(
        "UPDATE operations SET state = ?1, payload = ?2 WHERE request_id = ?3 AND operation_id = ?4",
        params![operation.state, encode(operation)?, operation.request_id, operation.id],
    ).map_err(|_| "Could not update the operation receipt")?;
    if count != 1 {
        return Err("The operation receipt being updated is missing".into());
    }
    Ok(())
}

fn insert_activation(db: &Connection, activation: &Activation) -> Result<(), String> {
    db.execute(
        "INSERT INTO activations (id, lab_id, state, payload) VALUES (?1, ?2, ?3, ?4)",
        params![
            activation.id,
            activation.lab_id,
            activation.state,
            encode(activation)?
        ],
    )
    .map_err(|_| "Could not insert the activation receipt")?;
    Ok(())
}

fn update_activation(db: &Connection, activation: &Activation) -> Result<(), String> {
    let count = db
        .execute(
            "UPDATE activations SET state = ?1, payload = ?2 WHERE id = ?3",
            params![activation.state, encode(activation)?, activation.id],
        )
        .map_err(|_| "Could not update the activation receipt")?;
    if count != 1 {
        return Err("The activation receipt being updated is missing".into());
    }
    Ok(())
}

fn commit(transaction: rusqlite::Transaction<'_>) -> Result<(), String> {
    transaction
        .commit()
        .map_err(|_| "Could not commit the receipt transaction".into())
}

fn encode(value: &impl Serialize) -> Result<String, String> {
    serde_json::to_string(value).map_err(|_| "Could not serialize receipt metadata".into())
}

fn decode<T: DeserializeOwned>(value: &str) -> Result<T, String> {
    serde_json::from_str(value).map_err(|_| "Stored receipt metadata is unreadable".into())
}

fn is_active(state: &str) -> bool {
    matches!(state, "queued" | "running")
}

fn interrupt(operation: &mut Operation) {
    operation.state = "interrupted".into();
    operation.error = Some(AppError::new(
        "RUNTIME_RESTARTED",
        "Handy restarted; inspect a fresh snapshot before a new operation",
    ));
}

struct Metadata {
    database_id: String,
    legacy_source: bool,
    published: bool,
}

struct MigrationPaths {
    legacy: PathBuf,
    backup: PathBuf,
    database: PathBuf,
    stage: PathBuf,
    stage_rollback_journal: PathBuf,
}

impl MigrationPaths {
    fn new(directory: &Path) -> Self {
        Self {
            legacy: directory.join("operations.v1.json"),
            backup: directory.join("operations.v1.backup.json"),
            database: directory.join(DATABASE_NAME),
            stage: directory.join("operations.v2.stage.sqlite3"),
            stage_rollback_journal: directory.join("operations.v2.stage.sqlite3-journal"),
        }
    }

    fn back_up(&self, bytes: &[u8]) -> Result<(), String> {
        if read_optional(&self.backup)?.as_deref() != Some(bytes) {
            let temporary = self.backup.with_extension("tmp");
            remove_if_present(&temporary)?;
            let mut file = create_private_file(&temporary)?;
            file.write_all(bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Could not write the private legacy journal backup")?;
            drop(file);
            replace_file(&temporary, &self.backup)?;
        }
        if read_optional(&self.backup)?.as_deref() != Some(bytes) {
            return Err("The private legacy journal backup could not be verified".into());
        }
        crate::store::sync_parent(&self.backup)
            .map_err(|_| "Could not confirm legacy journal backup durability".into())
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("Could not read receipt migration files".into()),
    }
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Could not clear an interrupted receipt migration stage".into()),
    }
}

fn create_private_file(path: &Path) -> Result<fs::File, String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|_| "Could not create a private receipt migration file".into())
}

fn replace_file(source: &Path, destination: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let target: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
            return Err("Could not publish a receipt migration file".into());
        }
    }
    #[cfg(not(windows))]
    fs::rename(source, destination).map_err(|_| "Could not publish a receipt migration file")?;
    crate::store::sync_parent(destination)
        .map_err(|_| "Could not confirm receipt migration file durability".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Profile(PathBuf);

    impl Profile {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("handy-receipts-{}", Uuid::new_v4().simple()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn paths(&self) -> MigrationPaths {
            MigrationPaths::new(&self.0)
        }

        fn open(&self) -> ReceiptStore {
            ReceiptStore::open(&self.0).unwrap()
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn operation(index: u128, state: &str, timestamp: u64) -> Operation {
        serde_json::from_value(json!({
            "id": Uuid::from_u128(100_000 + index).to_string(),
            "requestId": Uuid::from_u128(index).to_string(),
            "runtimeSessionId": "19eee5b0-3e6e-45d8-868b-c2651e72e767",
            "action": "start",
            "target": {"kind": "command", "id": "api"},
            "actor": {"kind": "ui", "sessionId": "desktop"},
            "state": state,
            "createdAt": timestamp,
            "serviceIds": ["api"],
            "results": [{"commandId": "api", "outcome": "started", "status": "running"}],
            "originalIntent": {
                "version": 1,
                "action": "start",
                "target": {"kind": "command", "id": "api"},
                "expectedSessionId": "19eee5b0-3e6e-45d8-868b-c2651e72e767"
            }
        }))
        .unwrap()
    }

    #[test]
    fn exact_local_build_provenance_is_scoped_and_survives_reopen() {
        use crate::application::Action;
        use crate::execution_bindings::local_build::BuildArtifact;

        let profile = Profile::new();
        let mut store = profile.open();
        let exact = BuildArtifact {
            image_id: format!("sha256:{}", "1".repeat(64)),
            revision: "2".repeat(40),
            recipe_digest: format!("sha256:{}", "3".repeat(64)),
            platform: "linux/amd64".into(),
            archive_digest: format!("sha256:{}", "4".repeat(64)),
            cache_allowed: false,
        };
        let mut success = operation(1, "succeeded", 1);
        success.action = Action::Build;
        success.build_artifact = Some(exact.clone());
        store.accept(&success, None).unwrap();

        let mut wrong_action = operation(2, "succeeded", 2);
        wrong_action.build_artifact = Some(exact.clone());
        store.accept(&wrong_action, None).unwrap();

        let mut failed = operation(3, "failed", 3);
        failed.action = Action::Build;
        failed.build_artifact = Some(exact.clone());
        store.accept(&failed, None).unwrap();
        drop(store);

        let store = profile.open();
        let needle = Some((
            exact.image_id.as_str(),
            exact.revision.as_str(),
            exact.recipe_digest.as_str(),
            exact.platform.as_str(),
        ));
        let matches = store
            .local_build_receipts("default", "api", needle)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, success.id);
        assert_eq!(matches[0].build_artifact.as_ref(), Some(&exact));
        assert!(store
            .local_build_receipts("default", "worker", needle)
            .unwrap()
            .is_empty());
        assert!(store
            .local_build_receipts("neighbor", "api", needle)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .local_build_receipts("default", "api", None)
                .unwrap()
                .len(),
            1
        );
    }

    fn activation() -> Activation {
        serde_json::from_value(json!({
            "id": "e8d668ae-2405-4cd4-99ae-a6ffb12e51be",
            "target": {"kind": "command", "id": "api"},
            "actor": {"kind": "ui", "sessionId": "desktop"},
            "state": "active",
            "serviceIds": ["api"],
        }))
        .unwrap()
    }

    fn write_legacy(
        paths: &MigrationPaths,
        operations: impl IntoIterator<Item = Operation>,
    ) -> Vec<u8> {
        let operations: BTreeMap<_, _> = operations
            .into_iter()
            .map(|op| (op.request_id.clone(), op))
            .collect();
        let bytes = serde_json::to_vec_pretty(&json!({
            "operations": operations,
            "activations": {(activation().id.clone()): activation()},
        }))
        .unwrap();
        fs::write(&paths.legacy, &bytes).unwrap();
        bytes
    }

    #[test]
    fn migrates_more_than_4096_and_preserves_receipts_results_and_original_intent() {
        let profile = Profile::new();
        let paths = profile.paths();
        let oldest = operation(1, "succeeded", 1);
        let pending = operation(4098, "queued", 4098);
        let source = write_legacy(
            &paths,
            (1..4098)
                .map(|index| operation(index, "succeeded", index as u64))
                .chain(std::iter::once(pending.clone())),
        );

        let store = profile.open();
        assert_eq!(store.operation_count().unwrap(), 4098);
        assert_eq!(store.activation_count().unwrap(), 1);
        assert!(store.current_activations().unwrap().is_empty());
        assert_eq!(
            store.activation(&activation().id).unwrap().unwrap().state,
            "interrupted"
        );
        assert_eq!(fs::read(&paths.backup).unwrap(), source);
        let marker_bytes = fs::read(&paths.legacy).unwrap();
        assert!(serde_json::from_slice::<LegacyJournal>(&marker_bytes).is_err());
        assert_eq!(
            store
                .operation(&pending.id)
                .unwrap()
                .unwrap()
                .error
                .unwrap()
                .code,
            "RUNTIME_RESTARTED"
        );
        drop(store);

        let mut store = profile.open();
        let fresh = operation(4099, "queued", 4099);
        store.accept(&fresh, None).unwrap();
        assert_eq!(store.active_operations().unwrap().len(), 1);
        assert_eq!(store.operation_count().unwrap(), 4099);
        for key in [&oldest.id, &oldest.request_id] {
            assert_eq!(
                encode(&store.operation(key).unwrap().unwrap()).unwrap(),
                encode(&oldest).unwrap()
            );
        }
    }

    #[test]
    fn premarker_database_is_reverified_against_current_v1_source() {
        let profile = Profile::new();
        let paths = profile.paths();
        let first = operation(1, "succeeded", 1);
        let bytes = write_legacy(&paths, [first.clone()]);
        create_private_file(&paths.database).unwrap();
        let mut unpublished = ReceiptStore::connect(&paths.database).unwrap();
        unpublished.create_schema("unpublished", true).unwrap();
        let mut journal: LegacyJournal = serde_json::from_slice(&bytes).unwrap();
        journal.recover();
        unpublished.import(&journal).unwrap();
        drop(unpublished);

        // The older binary can still accept work before the marker has been installed.
        let second = operation(2, "succeeded", 2);
        let new_source = write_legacy(&paths, [first, second.clone()]);
        let store = profile.open();
        assert_eq!(store.operation_count().unwrap(), 2);
        assert_eq!(
            store.operation(&second.id).unwrap().unwrap().request_id,
            second.request_id
        );
        assert_ne!(store.metadata().unwrap().database_id, "unpublished");
        assert_eq!(fs::read(&paths.backup).unwrap(), new_source);
    }

    #[test]
    fn interrupted_stage_is_rebuilt_and_matching_marker_requires_its_database() {
        let profile = Profile::new();
        let paths = profile.paths();
        write_legacy(&paths, [operation(1, "succeeded", 1)]);
        fs::write(&paths.stage, "unfinished stage").unwrap();
        drop(profile.open());
        fs::rename(&paths.database, paths.database.with_extension("moved")).unwrap();
        assert!(ReceiptStore::open(&profile.0).is_err());
        assert!(!paths.database.exists());

        let other = Profile::new();
        drop(other.open());
        fs::rename(other.paths().database, &paths.database).unwrap();
        assert_eq!(
            ReceiptStore::open(&profile.0).err().unwrap(),
            "The receipt database does not match the migration marker"
        );
    }

    #[test]
    fn resumes_after_marker_publication_before_finalizing_the_database() {
        let profile = Profile::new();
        let paths = profile.paths();
        let pending = operation(1, "queued", 1);
        let source = write_legacy(&paths, [pending.clone()]);
        create_private_file(&paths.database).unwrap();
        let mut staged = ReceiptStore::connect(&paths.database).unwrap();
        let database_id = Uuid::new_v4().to_string();
        staged.create_schema(&database_id, true).unwrap();
        let mut legacy: LegacyJournal = serde_json::from_slice(&source).unwrap();
        legacy.recover();
        staged.import(&legacy).unwrap();
        assert!(!staged.metadata().unwrap().published);
        drop(staged);
        paths.back_up(&source).unwrap();
        crate::store::write_private_json(
            &paths.legacy,
            &MigrationMarker {
                receipt_store_version: FORMAT_VERSION,
                database_id: database_id.clone(),
            },
        )
        .unwrap();

        for _ in 0..2 {
            let store = profile.open();
            let metadata = store.metadata().unwrap();
            assert!(metadata.published);
            assert_eq!(metadata.database_id, database_id);
            assert_eq!(
                store.operation(&pending.id).unwrap().unwrap().state,
                "interrupted"
            );
            assert_eq!(fs::read(&paths.backup).unwrap(), source);
        }
    }

    #[test]
    fn corrupt_legacy_and_missing_marker_fail_closed() {
        let profile = Profile::new();
        let paths = profile.paths();
        fs::write(&paths.legacy, "corrupt").unwrap();
        assert!(ReceiptStore::open(&profile.0).is_err());
        assert_eq!(fs::read_to_string(&paths.legacy).unwrap(), "corrupt");
        assert!(!paths.database.exists());

        fs::remove_file(&paths.legacy).unwrap();
        let mut store = profile.open();
        store.accept(&operation(1, "queued", 1), None).unwrap();
        drop(store);
        fs::remove_file(&paths.legacy).unwrap();
        assert!(ReceiptStore::open(&profile.0).is_err());
        let original = ReceiptStore::connect(&paths.database).unwrap();
        assert_eq!(original.operation_count().unwrap(), 1);
    }

    #[test]
    fn writes_are_atomic_and_restart_interrupts_unfinished_work() {
        let profile = Profile::new();
        let mut store = profile.open();
        let active = activation();
        let mut receipt = operation(1, "queued", 1);
        store.accept(&receipt, Some(&active)).unwrap();
        assert!(store
            .accept(&operation(2, "queued", 2), Some(&active))
            .is_err());
        assert!(store
            .operation(&operation(2, "queued", 2).id)
            .unwrap()
            .is_none());
        store.db.execute_batch("PRAGMA query_only=ON").unwrap();
        receipt.state = "running".into();
        assert!(store.checkpoint(&receipt, None).is_err());
        assert_eq!(
            store.operation(&receipt.id).unwrap().unwrap().state,
            "queued"
        );
        drop(store);

        let store = profile.open();
        assert!(store.active_operations().unwrap().is_empty());
        assert!(store.current_activations().unwrap().is_empty());
        assert_eq!(
            store.operation(&receipt.id).unwrap().unwrap().state,
            "interrupted"
        );
    }

    #[test]
    fn terminal_history_uses_a_stable_cursor_without_active_operations() {
        let profile = Profile::new();
        let mut store = profile.open();
        for index in 1..=5 {
            store
                .accept(&operation(index, "succeeded", 1), None)
                .unwrap();
        }
        store.accept(&operation(6, "queued", 2), None).unwrap();
        let first = store.history(None, 2).unwrap();
        assert_eq!(
            first.operations[0].request_id,
            operation(5, "", 1).request_id
        );
        assert_eq!(
            first.operations[1].request_id,
            operation(4, "", 1).request_id
        );
        let second = store.history(first.next_cursor.as_ref(), 2).unwrap();
        assert_eq!(
            second.operations[0].request_id,
            operation(3, "", 1).request_id
        );
        assert_eq!(
            second.operations[1].request_id,
            operation(2, "", 1).request_id
        );
        let last = store.history(second.next_cursor.as_ref(), 2).unwrap();
        assert_eq!(
            last.operations[0].request_id,
            operation(1, "", 1).request_id
        );
        assert!(last.next_cursor.is_none());
        assert!(store.history(None, 201).is_err());
        assert_eq!(
            store.active_operations().unwrap()[0].request_id,
            operation(6, "", 2).request_id
        );
    }
    #[test]
    fn history_filters_are_applied_before_pagination_and_resolve_a_release_target() {
        let profile = Profile::new();
        let mut store = profile.open();
        let mut first = operation(1, "succeeded", 1);
        let activation = activation();
        first.activation_id = Some(activation.id.clone());
        store.accept(&first, Some(&activation)).unwrap();
        let mut release = operation(2, "failed", 2);
        release.action = crate::application::Action::Stop;
        release.target = None;
        release.activation_id = Some(activation.id.clone());
        release.actor = crate::application::Actor::agent();
        store.accept(&release, None).unwrap();
        let newest = operation(3, "succeeded", 3);
        store.accept(&newest, None).unwrap();

        let filters = HistoryFilter {
            state: Some("failed".into()),
            target: Some("api".into()),
            initiator: Some(release.actor.session_id.clone()),
        };
        let page = store.history_filtered(None, 1, &filters).unwrap();
        assert_eq!(page.operations[0].id, release.id);
        assert!(page.next_cursor.is_none());
        let desktop = HistoryFilter {
            initiator: Some("ui".into()),
            ..Default::default()
        };
        let page = store.history_filtered(None, 1, &desktop).unwrap();
        assert_eq!(page.operations[0].id, newest.id);
        assert_eq!(
            store
                .history_filtered(page.next_cursor.as_ref(), 1, &desktop)
                .unwrap()
                .operations[0]
                .id,
            first.id
        );
    }
}
