//! Native client for the desktop-owned automation endpoint.

use crate::ipc;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService, ServiceError};
use rmcp::ServiceExt;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::PathBuf;
use tokio::time::{sleep_until, timeout_at, Duration, Instant};
use uuid::Uuid;

const SETUP_LIMIT: Duration = Duration::from_secs(10);
const CALL_LIMIT: Duration = Duration::from_secs(30);
const DEFAULT_WAIT: Duration = Duration::from_secs(30);
const WAIT_INTERVAL: Duration = Duration::from_millis(150);
const MAX_DEFINITION_BYTES: u64 = 256 * 1024;

const HELP: &str = "Handy local automation\n\
\nUsage: handy [--connection PATH] COMMAND [OPTIONS]\n\
\nCommands:\n\
  labs                  List, create, inspect, snapshot or restore labs\n\
  status                Report session, health and service counts\n\
  projects list         List project IDs and names\n\
  recipes               List, export or import portable recipes\n\
  services list         Find saved services by name, exact ID, project, recipe or status\n\
  activations list      Inspect current claims and their initiators\n\
  start                 Acquire a project, recipe or service\n\
  stop                  Release one activation\n\
  wait                  Observe one activation becoming ready\n\
  operation get ID      Read a receipt by operation or request ID\n\
  operation wait ID     Wait for a terminal receipt\n\
  operations list       Read recent operation history\n\
  logs                  Read a filtered, bounded log page\n\
  definitions           Inspect, validate, preview or apply a service or recipe\n\
  bindings              List, inspect or preview worktree bindings\n\
  restart               Restart one instance with its selected binding\n\
  switch                Apply a previewed binding switch\n\
  images                List, discover, refresh, preview, switch or restore images\n\
  endpoints             List, inspect or observe approved endpoints\n\
  resources             Inspect, forecast and review local resource policy\n\
  integration           Review a disposable integration scenario\n\
  control               Discover or invoke owner-approved desktop actions\n\
  mcp                   Forward MCP over standard input and output\n\
\nHandy must be open with local automation enabled. Help and version work offline.\n\
Use --json for a single JSON result. Run handy COMMAND --help for options.\n\
Example: handy services list --status failed --fields id,name,status --json\n\
\nExit codes: 0 success, 1 other failure, 2 arguments, 3 unavailable/access,\n\
4 missing or conflicting request, 5 terminal operation failure, 6 wait deadline.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Control,
    LabList,
    LabCreate,
    LabInspect,
    LabSnapshot,
    LabRestorePreview,
    IntegrationPreview,
    ResourcesStatus,
    ResourcesUsage,
    ResourcesPlan,
    ResourcesPolicy,
    ResourcesPreview,
    ResourcesApply,
    ResourcesStorage,
    LabRestoreApply,
    Status,
    Projects,
    Recipes,
    RecipeExport,
    RecipeImportPreview,
    RecipeImportApply,
    Services,
    Activations,
    Start,
    LaunchPlan,
    ActivationReadiness,
    Stop,
    Get,
    Wait,
    Operations,
    Logs,
    DefinitionInspect,
    DefinitionValidate,
    DefinitionPreview,
    DefinitionApply,
    BindingList,
    BindingInspect,
    BindingPreview,
    Restart,
    Switch,
    ImageList,
    ImageRefresh,
    ImagePreview,
    ImageSwitch,
    ImageRestore,
    ImageDiscover,
    ImageBuildPreview,
    EndpointList,
    EndpointInspect,
    EndpointObserve,
}

impl Command {
    fn parse(name: &str, arguments: &mut impl Iterator<Item = OsString>) -> Result<Self, Failure> {
        let subcommand = |arguments: &mut dyn Iterator<Item = OsString>, expected: &str| {
            if arguments.next().as_deref() == Some(expected.as_ref()) {
                Ok(())
            } else {
                Err(Failure::arguments(format!(
                    "Usage: handy {name} {expected}"
                )))
            }
        };
        match name {
            "labs" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("list") => Ok(Self::LabList),
                Some("create") => Ok(Self::LabCreate),
                Some("inspect") => Ok(Self::LabInspect),
                Some("snapshot") => Ok(Self::LabSnapshot),
                Some("restore") => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                    Some("preview") => Ok(Self::LabRestorePreview),
                    Some("apply") => Ok(Self::LabRestoreApply),
                    _ => Err(Failure::arguments("Usage: handy labs restore preview|apply")),
                },
                _ => Err(Failure::arguments("Usage: handy labs list|create|inspect|snapshot|restore")),
            },
            "control" => Ok(Self::Control),
            "status" => Ok(Self::Status),
            "projects" => {
                subcommand(arguments, "list")?;
                Ok(Self::Projects)
            }
            "resources" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("status") => Ok(Self::ResourcesStatus),
                Some("usage") => Ok(Self::ResourcesUsage),
                Some("plan") => Ok(Self::ResourcesPlan),
                Some("policy") => Ok(Self::ResourcesPolicy),
                Some("preview") => Ok(Self::ResourcesPreview),
                Some("apply") => Ok(Self::ResourcesApply),
                Some("storage") => Ok(Self::ResourcesStorage),
                _ => Err(Failure::arguments("Usage: handy resources status|usage|plan|policy|preview|apply|storage")),
            },
            "recipes" => match arguments.next().as_deref().and_then(|argument| argument.to_str()) {
                Some("list") => Ok(Self::Recipes),
                Some("export") => Ok(Self::RecipeExport),
                Some("import") => match arguments.next().as_deref().and_then(|argument| argument.to_str()) {
                    Some("preview") => Ok(Self::RecipeImportPreview),
                    Some("apply") => Ok(Self::RecipeImportApply),
                    _ => Err(Failure::arguments("Usage: handy recipes import preview|apply")),
                },
                _ => Err(Failure::arguments("Usage: handy recipes list|export|import")),
            },
            "services" => {
                subcommand(arguments, "list")?;
                Ok(Self::Services)
            }
            "activations" => {
                subcommand(arguments, "list")?;
                Ok(Self::Activations)
            }
            "operations" => {
                subcommand(arguments, "list")?;
                Ok(Self::Operations)
            }
            "operation" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("get") => Ok(Self::Get),
                Some("wait") => Ok(Self::Wait),
                _ => Err(Failure::arguments("Usage: handy operation get|wait ID")),
            },
            "definitions" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("inspect") => Ok(Self::DefinitionInspect),
                Some("validate") => Ok(Self::DefinitionValidate),
                Some("preview") => Ok(Self::DefinitionPreview),
                Some("apply") => Ok(Self::DefinitionApply),
                _ => Err(Failure::arguments(
                    "Usage: handy definitions inspect|validate|preview|apply",
                )),
            },
            "bindings" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("list") => Ok(Self::BindingList),
                Some("inspect") => Ok(Self::BindingInspect),
                Some("preview") => Ok(Self::BindingPreview),
                _ => Err(Failure::arguments(
                    "Usage: handy bindings list|inspect|preview",
                )),
            },
            "images" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("list") => Ok(Self::ImageList),
                Some("refresh") => Ok(Self::ImageRefresh),
                Some("preview") => Ok(Self::ImagePreview),
                Some("switch") => Ok(Self::ImageSwitch),
                Some("restore") => Ok(Self::ImageRestore),
                Some("discover") => Ok(Self::ImageDiscover),
                Some("build") => {
                    subcommand(arguments, "preview")?;
                    Ok(Self::ImageBuildPreview)
                }
                _ => Err(Failure::arguments(
                    "Usage: handy images list|discover|refresh|preview|switch|restore|build preview",
                )),
            },
            "integration" => {
                subcommand(arguments, "preview")?;
                Ok(Self::IntegrationPreview)
            }
            "endpoints" => match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
                Some("list") => Ok(Self::EndpointList),
                Some("inspect") => Ok(Self::EndpointInspect),
                Some("observe") => Ok(Self::EndpointObserve),
                _ => Err(Failure::arguments(
                    "Usage: handy endpoints list|inspect|observe",
                )),
            },
            "restart" => Ok(Self::Restart),
            "switch" => Ok(Self::Switch),
            "start" => Ok(Self::Start),
            "wait" => Ok(Self::ActivationReadiness),
            "stop" => Ok(Self::Stop),
            "logs" => Ok(Self::Logs),
            _ => Err(Failure::arguments(
                "Unknown Handy command. Run handy --help.",
            )),
        }
    }

    fn allowed(self, option: &str) -> bool {
        if matches!(option, "--limit" | "--cursor") {
            return matches!(
                self,
                Self::Projects
                    | Self::Recipes
                    | Self::Services
                    | Self::Activations
                    | Self::Operations
                    | Self::Logs
                    | Self::ImageList
                    | Self::ImageRefresh
            );
        }
        if self.writes()
            && matches!(
                option,
                "--request-id" | "--session" | "--wait" | "--timeout" | "--verbose"
            )
        {
            return true;
        }
        if option == "--lab"
            && matches!(
                self,
                Self::Status
                    | Self::Projects
                    | Self::Recipes
                    | Self::Services
                    | Self::Activations
                    | Self::Operations
                    | Self::Logs
                    | Self::Start
                    | Self::Stop
            )
        {
            return true;
        }
        if option == "--all-labs"
            && matches!(
                self,
                Self::Status
                    | Self::Projects
                    | Self::Recipes
                    | Self::Services
                    | Self::Activations
                    | Self::Operations
            )
        {
            return true;
        }
        match self {
            Self::Control => matches!(option, "--file" | "--stdin" | "--confirm"),
            Self::LabCreate => matches!(option, "--name" | "--session" | "--request-id"),
            Self::ResourcesStatus | Self::ResourcesUsage | Self::ResourcesPolicy => {
                matches!(option, "--lab" | "--fields")
            }
            Self::ResourcesStorage => matches!(option, "--lab" | "--fields" | "--engine-service"),
            Self::ResourcesPlan => matches!(
                option,
                "--lab" | "--project" | "--recipe" | "--service" | "--fields"
            ),
            Self::ResourcesPreview => matches!(option, "--file" | "--stdin"),
            Self::ResourcesApply => matches!(
                option,
                "--preview"
                    | "--session"
                    | "--config-revision"
                    | "--policy-revision"
                    | "--request-id"
            ),
            Self::LabInspect => matches!(option, "--lab" | "--resources"),
            Self::LabSnapshot => option == "--lab",
            Self::LabRestorePreview | Self::IntegrationPreview => {
                matches!(option, "--file" | "--stdin")
            }
            Self::LabRestoreApply => matches!(option, "--lab" | "--preview" | "--session"),
            Self::RecipeExport => matches!(option, "--recipe" | "--project"),
            Self::RecipeImportPreview => matches!(option, "--input" | "--stdin" | "--reuse"),
            Self::RecipeImportApply => matches!(
                option,
                "--preview" | "--session" | "--config-revision" | "--request-id"
            ),
            Self::BindingList => matches!(option, "--lab" | "--service"),
            Self::BindingInspect => matches!(option, "--lab" | "--binding"),
            Self::BindingPreview => matches!(option, "--instance" | "--binding"),
            Self::Restart => matches!(option, "--instance" | "--preview"),
            Self::Switch => matches!(option, "--instance" | "--binding" | "--preview"),
            Self::ImageList | Self::ImageRefresh => matches!(
                option,
                "--lab" | "--service" | "--source" | "--pr" | "--commit"
            ),
            Self::ImagePreview => matches!(
                option,
                "--lab" | "--service" | "--session" | "--candidate" | "--restore" | "--allow-pull"
            ),
            Self::ImageSwitch | Self::ImageRestore => option == "--preview",
            Self::ImageDiscover => matches!(
                option,
                "--lab" | "--service" | "--source" | "--commit" | "--pr" | "--tag" | "--after-tag"
            ),
            Self::EndpointInspect | Self::EndpointObserve => option == "--endpoint",
            Self::Services => matches!(
                option,
                "--project"
                    | "--recipe"
                    | "--service"
                    | "--status"
                    | "--health"
                    | "--managed"
                    | "--name"
                    | "--fields"
            ),
            Self::Start => matches!(
                option,
                "--project" | "--recipe" | "--service" | "--lab" | "--dry-run" | "--wait-for"
            ),
            Self::ActivationReadiness => {
                matches!(option, "--activation" | "--for" | "--timeout" | "--lab")
            }
            Self::Stop => option == "--activation",
            Self::Get => option == "--verbose",
            Self::Wait => matches!(option, "--timeout" | "--verbose"),
            Self::Operations => matches!(option, "--state" | "--target" | "--initiator"),
            Self::Logs => matches!(
                option,
                "--service" | "--stream" | "--since" | "--contains" | "--max-bytes"
            ),
            Self::DefinitionInspect => matches!(option, "--service" | "--recipe"),
            Self::DefinitionValidate | Self::DefinitionPreview | Self::ImageBuildPreview => {
                matches!(option, "--file" | "--stdin")
            }
            Self::DefinitionApply => matches!(
                option,
                "--preview" | "--session" | "--config-revision" | "--request-id"
            ),
            _ => false,
        }
    }

    fn tool(self) -> &'static str {
        match self {
            Self::Control => "handy_control",
            Self::LabList => "handy_lab_list",
            Self::LabCreate => "handy_lab_create",
            Self::LabInspect => "handy_lab_inspect",
            Self::LabSnapshot => "handy_lab_snapshot",
            Self::LabRestorePreview => "handy_lab_restore_preview",
            Self::ResourcesStatus => "handy_resources_status",
            Self::ResourcesUsage => "handy_resources_usage",
            Self::ResourcesPlan => "handy_resources_plan",
            Self::ResourcesPolicy => "handy_resources_policy",
            Self::ResourcesPreview => "handy_resources_preview",
            Self::ResourcesApply => "handy_resources_apply",
            Self::ResourcesStorage => "handy_resources_storage",
            Self::IntegrationPreview => "handy_integration_preview",
            Self::LabRestoreApply => "handy_lab_restore_apply",
            Self::Status => "handy_health",
            Self::Projects => "handy_list_projects",
            Self::Recipes => "handy_list_recipes",
            Self::RecipeExport => "handy_recipe_export",
            Self::RecipeImportPreview => "handy_recipe_import_preview",
            Self::RecipeImportApply => "handy_recipe_import_apply",
            Self::Services => "handy_list_services",
            Self::Activations => "handy_list_activations",
            Self::Start => "handy_start",
            Self::LaunchPlan => "handy_launch_plan",
            Self::ActivationReadiness => "handy_activation_readiness",
            Self::Stop => "handy_stop",
            Self::Get | Self::Wait => "handy_operation",
            Self::Operations => "handy_list_operations",
            Self::Logs => "handy_logs",
            Self::DefinitionInspect => "handy_definition_inspect",
            Self::DefinitionValidate => "handy_definition_validate",
            Self::DefinitionPreview => "handy_definition_preview",
            Self::DefinitionApply => "handy_definition_apply",
            Self::BindingList => "handy_list_bindings",
            Self::BindingInspect => "handy_binding_inspect",
            Self::BindingPreview => "handy_binding_preview",
            Self::Restart => "handy_restart",
            Self::Switch => "handy_switch",
            Self::ImageList => "handy_image_list",
            Self::ImageRefresh => "handy_image_refresh",
            Self::ImagePreview => "handy_image_preview",
            Self::ImageSwitch => "handy_image_switch",
            Self::ImageRestore => "handy_image_restore",
            Self::ImageDiscover => "handy_image_discover",
            Self::ImageBuildPreview => "handy_image_build_preview",
            Self::EndpointList => "handy_endpoint_list",
            Self::EndpointInspect => "handy_endpoint_inspect",
            Self::EndpointObserve => "handy_endpoint_observe",
        }
    }

    fn writes(self) -> bool {
        matches!(
            self,
            Self::Start
                | Self::Stop
                | Self::Restart
                | Self::Switch
                | Self::ImageSwitch
                | Self::ImageRestore
        )
    }
}

enum JsonInput {
    File(PathBuf),
    Stdin,
}

impl JsonInput {
    fn from_source(file: Option<PathBuf>, stdin: bool, option: &str) -> Result<Self, Failure> {
        match (file, stdin) {
            (Some(path), false) if path == PathBuf::from("-") => Ok(Self::Stdin),
            (Some(path), false) => Ok(Self::File(path)),
            (None, true) => Ok(Self::Stdin),
            _ => Err(Failure::arguments(format!(
                "Provide either {option} PATH or --stdin"
            ))),
        }
    }

    fn read_bytes(self) -> Result<Vec<u8>, Failure> {
        let reader: Box<dyn Read> = match self {
            Self::File(path) => {
                if !path.is_file() {
                    return Err(Failure::arguments(
                        "The JSON input path must be a regular file",
                    ));
                }
                Box::new(
                    std::fs::File::open(path)
                        .map_err(|_| Failure::arguments("Could not open the JSON file"))?,
                )
            }
            Self::Stdin => Box::new(io::stdin().lock()),
        };
        let mut bytes = Vec::new();
        reader
            .take(MAX_DEFINITION_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::arguments("Could not read the JSON input"))?;
        if bytes.len() as u64 > MAX_DEFINITION_BYTES {
            return Err(Failure::arguments("JSON input exceeds 256 KiB"));
        }
        Ok(bytes)
    }

    fn read(self) -> Result<Map<String, Value>, Failure> {
        serde_json::from_slice(&self.read_bytes()?)
            .map_err(|_| Failure::arguments("Provide one UTF-8 JSON object"))
    }
}

struct Options {
    command: Command,
    arguments: Map<String, Value>,
    connection: Option<PathBuf>,
    definition_input: Option<JsonInput>,
    wait: Option<Duration>,
    wait_ready: bool,
    verbose: bool,
}

fn option_value(
    arguments: &mut impl Iterator<Item = OsString>,
    name: &str,
) -> Result<String, Failure> {
    match arguments.next().and_then(|value| value.into_string().ok()) {
        Some(value) if !value.is_empty() && !value.starts_with("--") => Ok(value),
        _ => Err(Failure::arguments(format!("{name} requires a value"))),
    }
}

fn duration(value: &str) -> Result<Duration, Failure> {
    let (quantity, scale) = if let Some(value) = value.strip_suffix("ms") {
        (value, 1)
    } else if let Some(value) = value.strip_suffix('s') {
        (value, 1_000)
    } else if let Some(value) = value.strip_suffix('m') {
        (value, 60_000)
    } else if let Some(value) = value.strip_suffix('h') {
        (value, 3_600_000)
    } else {
        (value, 1_000)
    };
    quantity
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(scale))
        .filter(|millis| *millis > 0)
        .map(Duration::from_millis)
        .filter(|duration| Instant::now().checked_add(*duration).is_some())
        .ok_or_else(|| Failure::arguments("Timeout must be a positive duration, such as 30s"))
}

fn integer(
    flags: &BTreeMap<String, String>,
    name: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, Failure> {
    match flags.get(name) {
        None => Ok(default),
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|value| (min..=max).contains(value))
            .ok_or_else(|| Failure::arguments(format!("{name} must be between {min} and {max}"))),
    }
}

fn required<'a>(flags: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str, Failure> {
    flags
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| Failure::arguments(format!("Provide {name}")))
}

fn binding_or_image_args(
    command: Command,
    flags: &BTreeMap<String, String>,
    request: &mut Map<String, Value>,
) -> Result<(), Failure> {
    let required_flags: &[&str] = match command {
        Command::BindingInspect => &["--binding"],
        Command::BindingPreview => &["--instance"],
        Command::ImageList | Command::ImageRefresh => &["--service"],
        Command::ImagePreview => &["--service"],
        Command::ImageDiscover => &["--service", "--source"],
        Command::EndpointInspect | Command::EndpointObserve => &["--endpoint"],
        _ => &[],
    };
    for flag in required_flags {
        required(flags, flag)?;
    }
    for (flag, key) in [
        ("--lab", "labId"),
        ("--service", "serviceId"),
        ("--binding", "bindingId"),
        ("--instance", "instanceId"),
        ("--candidate", "candidateId"),
        ("--source", "sourceId"),
        ("--commit", "commit"),
        ("--cursor", "cursor"),
        ("--session", "expectedSessionId"),
        ("--endpoint", "endpointId"),
        ("--tag", "tag"),
        ("--after-tag", "afterTag"),
    ] {
        if let Some(value) = flags.get(flag) {
            request.insert(key.into(), json!(value));
        }
    }
    if matches!(
        command,
        Command::ImageList | Command::ImageRefresh | Command::ImagePreview | Command::ImageDiscover
    ) {
        request
            .entry("labId".to_owned())
            .or_insert_with(|| json!("default"));
    }
    if matches!(command, Command::ImageList | Command::ImageRefresh) {
        request.insert(
            "limit".into(),
            json!(integer(flags, "--limit", 50, 1, 200)?),
        );
    }
    if flags.contains_key("--pr") {
        request.insert(
            "pullRequest".into(),
            json!(integer(flags, "--pr", 0, 1, u64::MAX)?),
        );
    }
    if command == Command::ImagePreview {
        let restore = flags.contains_key("--restore");
        if restore == flags.contains_key("--candidate") {
            return Err(Failure::arguments(
                "Provide exactly one of --candidate or --restore",
            ));
        }
        request.insert("restore".into(), json!(restore));
        request.insert(
            "pullRequested".into(),
            json!(flags.contains_key("--allow-pull")),
        );
    }
    Ok(())
}

fn parse(
    mut arguments: impl Iterator<Item = OsString>,
    connection: Option<PathBuf>,
    json: bool,
) -> Result<Options, Failure> {
    let name = option_value(&mut arguments, "command")?;
    let mut command = Command::parse(&name, &mut arguments)?;
    let mut request = Map::new();
    if command == Command::Control {
        let action = option_value(&mut arguments, "control action")?;
        if action.len() > 96
            || !action
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase)
            || !action
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(Failure::arguments(
                "Use an exact action name from handy control list",
            ));
        }
        request.insert("action".into(), Value::String(action));
    }
    if matches!(command, Command::Get | Command::Wait) {
        let id = option_value(&mut arguments, "operation ID")?;
        request.insert("id".into(), Value::String(id));
    }
    let mut arguments = arguments.peekable();
    let mut flags = BTreeMap::new();
    let mut file = None;
    while let Some(argument) = arguments.next() {
        let argument = argument.to_str().unwrap_or_default();
        let (flag, inline) = argument
            .split_once('=')
            .map_or((argument, None), |(flag, value)| (flag, Some(value)));
        if !command.allowed(flag) {
            return Err(Failure::arguments(format!(
                "Unsupported option for {name}. Run handy {name} --help."
            )));
        }
        if matches!(flag, "--file" | "--input") {
            if file.is_some() {
                return Err(Failure::arguments(format!("{flag} may only appear once")));
            }
            let path = inline
                .map(OsString::from)
                .or_else(|| {
                    arguments.next_if(|value| {
                        command != Command::Control || !value.to_string_lossy().starts_with("--")
                    })
                })
                .filter(|path| !path.is_empty())
                .ok_or_else(|| Failure::arguments(format!("{flag} requires a path")))?;
            file = Some(PathBuf::from(path));
            continue;
        }
        let value = match (flag, inline) {
            (
                "--wait" | "--verbose" | "--stdin" | "--restore" | "--allow-pull" | "--all-labs"
                | "--dry-run" | "--resources" | "--confirm",
                None,
            ) => "true".into(),
            (
                "--wait" | "--verbose" | "--stdin" | "--restore" | "--allow-pull" | "--all-labs"
                | "--dry-run" | "--resources" | "--confirm",
                Some(_),
            ) => {
                return Err(Failure::arguments(format!("{flag} does not take a value")));
            }
            ("--contains", Some(value)) => value.to_owned(),
            (_, Some(value)) if !value.is_empty() => value.to_owned(),
            (_, Some(_)) => return Err(Failure::arguments(format!("{flag} requires a value"))),
            ("--managed", None)
                if arguments
                    .peek()
                    .is_none_or(|arg| arg.to_string_lossy().starts_with("--")) =>
            {
                "true".into()
            }
            _ => option_value(&mut arguments, flag)?,
        };
        if flags.insert(flag.to_owned(), value).is_some() {
            return Err(Failure::arguments(format!("{flag} may only appear once")));
        }
    }

    let verbose = flags.contains_key("--verbose");
    let wait_ready = flags.contains_key("--wait-for") || command == Command::ActivationReadiness;
    if command == Command::Start
        && flags
            .get("--wait-for")
            .is_some_and(|value| value != "ready")
    {
        return Err(Failure::arguments("--wait-for accepts ready"));
    }
    if command == Command::ActivationReadiness && required(&flags, "--for")? != "ready" {
        return Err(Failure::arguments("--for accepts ready"));
    }
    if command == Command::Start && flags.contains_key("--dry-run") {
        if flags.keys().any(|flag| {
            matches!(
                flag.as_str(),
                "--wait" | "--wait-for" | "--timeout" | "--session" | "--request-id" | "--verbose"
            )
        }) {
            return Err(Failure::arguments(
                "--dry-run accepts only a target and optional lab",
            ));
        }
        command = Command::LaunchPlan;
    }
    if command == Command::Start && wait_ready && flags.contains_key("--wait") {
        return Err(Failure::arguments("Use either --wait or --wait-for ready"));
    }
    let wait = command == Command::Wait || wait_ready || flags.contains_key("--wait");
    if !wait && flags.contains_key("--timeout") {
        return Err(Failure::arguments("--timeout requires a wait"));
    }
    let wait = if wait {
        Some(
            flags
                .get("--timeout")
                .map_or(Ok(DEFAULT_WAIT), |value| duration(value))?,
        )
    } else {
        None
    };

    if matches!(
        command,
        Command::Start | Command::LaunchPlan | Command::ResourcesPlan
    ) {
        let mut targets = [
            ("--project", "project"),
            ("--recipe", "group"),
            ("--service", "command"),
        ]
        .into_iter()
        .filter_map(|(key, kind)| flags.get(key).map(|id| (kind, id)));
        let Some((kind, id)) = targets.next().filter(|_| targets.next().is_none()) else {
            return Err(Failure::arguments(
                "Provide exactly one of --project, --recipe or --service",
            ));
        };
        request.insert("target".into(), json!({"kind": kind, "id": id}));
    }
    if command == Command::ActivationReadiness {
        let id = Uuid::parse_str(required(&flags, "--activation")?)
            .map_err(|_| Failure::arguments("--activation requires a UUID"))?;
        request.insert("activationId".into(), json!(id.to_string()));
    }

    let mut definition_input = None;
    if command == Command::Control {
        if request["action"] == "list" {
            if file.is_some() || !flags.is_empty() {
                return Err(Failure::arguments("Usage: handy control list [--json]"));
            }
            request.insert("input".into(), json!({}));
        } else {
            definition_input = Some(JsonInput::from_source(
                file,
                flags.contains_key("--stdin"),
                "--file",
            )?);
            if flags.contains_key("--confirm") {
                request.insert("confirm".into(), Value::Bool(true));
            }
        }
    } else if command == Command::RecipeExport {
        let (kind, id) = match (flags.get("--recipe"), flags.get("--project")) {
            (Some(id), None) => ("recipe", id),
            (None, Some(id)) => ("project", id),
            _ => {
                return Err(Failure::arguments(
                    "Provide exactly one of --recipe or --project",
                ))
            }
        };
        request.insert("target".into(), json!({"kind":kind,"id":id}));
    } else if command == Command::RecipeImportPreview {
        definition_input = Some(JsonInput::from_source(
            file,
            flags.contains_key("--stdin"),
            "--input",
        )?);
        if let Some(reuse) = flags.get("--reuse") {
            let choices: Vec<Value> = serde_json::from_str(reuse).map_err(|_| {
                Failure::arguments("--reuse requires a JSON array of bundleId and localId objects")
            })?;
            request.insert("reuse".into(), json!(choices));
        }
    } else if command == Command::DefinitionInspect {
        let (kind, id) = match (flags.get("--service"), flags.get("--recipe")) {
            (Some(id), None) => ("service", id),
            (None, Some(id)) => ("recipe", id),
            _ => {
                return Err(Failure::arguments(
                    "Provide exactly one of --service or --recipe",
                ))
            }
        };
        request.insert("kind".into(), json!(kind));
        request.insert("id".into(), json!(id));
    } else if matches!(
        command,
        Command::DefinitionValidate
            | Command::DefinitionPreview
            | Command::ImageBuildPreview
            | Command::LabRestorePreview
            | Command::IntegrationPreview
            | Command::ResourcesPreview
    ) {
        definition_input = Some(JsonInput::from_source(
            file,
            flags.contains_key("--stdin"),
            "--file",
        )?);
    } else if matches!(
        command,
        Command::DefinitionApply | Command::RecipeImportApply | Command::ResourcesApply
    ) {
        for (flag, key) in [
            ("--preview", "previewId"),
            ("--session", "expectedSessionId"),
            ("--request-id", "requestId"),
        ] {
            let value = flags
                .get(flag)
                .and_then(|value| Uuid::parse_str(value).ok())
                .ok_or_else(|| Failure::arguments(format!("{flag} requires a UUID")))?;
            request.insert(key.into(), json!(value.to_string()));
        }
        let revision = flags
            .get("--config-revision")
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| Failure::arguments("--config-revision requires the preview revision"))?;
        request.insert("expectedConfigRevision".into(), json!(revision));
        if command == Command::ResourcesApply {
            let policy = required(&flags, "--policy-revision")?
                .parse::<u64>()
                .map_err(|_| {
                    Failure::arguments("--policy-revision requires the preview revision")
                })?;
            request.insert("expectedPolicyRevision".into(), json!(policy));
        }
    } else if matches!(
        command,
        Command::ResourcesStatus
            | Command::ResourcesUsage
            | Command::ResourcesPlan
            | Command::ResourcesPolicy
            | Command::ResourcesStorage
    ) {
        if let Some(value) = flags.get("--fields") {
            let fields: Vec<_> = value.split(',').collect();
            if fields.len() > 24
                || fields
                    .iter()
                    .any(|field| field.is_empty() || field.len() > 64)
            {
                return Err(Failure::arguments(
                    "--fields requires up to 24 comma-separated field names",
                ));
            }
            request.insert("fields".into(), json!(fields));
        }
        if let Some(service) = flags.get("--engine-service") {
            request.insert("engineServiceId".into(), json!(service));
        }
    } else if command == Command::LabCreate {
        request.insert("name".into(), json!(required(&flags, "--name")?));
        for (flag, key) in [
            ("--session", "expectedSessionId"),
            ("--request-id", "requestId"),
        ] {
            let value = Uuid::parse_str(required(&flags, flag)?)
                .map_err(|_| Failure::arguments(format!("{flag} requires a UUID")))?;
            request.insert(key.into(), json!(value.to_string()));
        }
    } else if command == Command::LabRestoreApply {
        for (flag, key) in [
            ("--session", "expectedSessionId"),
            ("--preview", "previewId"),
        ] {
            let value = Uuid::parse_str(required(&flags, flag)?)
                .map_err(|_| Failure::arguments(format!("{flag} requires a UUID")))?;
            request.insert(key.into(), json!(value.to_string()));
        }
        request.insert("labId".into(), json!(required(&flags, "--lab")?));
    } else if command.writes() {
        if json && (!flags.contains_key("--request-id") || !flags.contains_key("--session")) {
            return Err(Failure::arguments(
                "JSON mutations require --request-id UUID and --session ID",
            ));
        }
        let request_id = match flags.get("--request-id") {
            Some(value) => Uuid::parse_str(value)
                .map_err(|_| Failure::arguments("--request-id must be a UUID"))?,
            None => Uuid::new_v4(),
        };
        request.insert("requestId".into(), json!(request_id.to_string()));
        if let Some(session) = flags.get("--session") {
            request.insert("expectedSessionId".into(), json!(session));
        }
        if command == Command::Stop {
            let activation = flags
                .get("--activation")
                .ok_or_else(|| Failure::arguments("Provide the exact --activation ID"))?;
            request.insert("activationId".into(), json!(activation));
        } else if command != Command::Start {
            if matches!(command, Command::Restart | Command::Switch) {
                request.insert("instanceId".into(), json!(required(&flags, "--instance")?));
            }
            if command == Command::Switch {
                request.insert("bindingId".into(), json!(required(&flags, "--binding")?));
            }
            if command != Command::Restart {
                request.insert("previewId".into(), json!(required(&flags, "--preview")?));
            } else if let Some(preview) = flags.get("--preview") {
                request.insert("previewId".into(), json!(preview));
            }
        }
    } else if matches!(
        command,
        Command::BindingList
            | Command::BindingInspect
            | Command::BindingPreview
            | Command::ImageList
            | Command::ImageRefresh
            | Command::ImagePreview
            | Command::ImageDiscover
            | Command::EndpointList
            | Command::EndpointInspect
            | Command::EndpointObserve
    ) {
        binding_or_image_args(command, &flags, &mut request)?;
    } else if !matches!(command, Command::LaunchPlan | Command::ActivationReadiness) {
        match command {
            Command::Status
            | Command::Projects
            | Command::Recipes
            | Command::Services
            | Command::Logs => {
                request.insert("compact".into(), Value::Bool(true));
            }
            _ => {}
        }
        if matches!(
            command,
            Command::Projects
                | Command::Recipes
                | Command::Services
                | Command::Activations
                | Command::Operations
        ) {
            request.insert(
                "limit".into(),
                json!(integer(&flags, "--limit", 50, 1, 200)?),
            );
        } else if command == Command::Logs {
            request.insert(
                "maxEntries".into(),
                json!(integer(&flags, "--limit", 50, 1, 1_000)?),
            );
            request.insert(
                "maxBytes".into(),
                json!(integer(&flags, "--max-bytes", 16_384, 1_024, 1_048_576)?),
            );
        }
        let service_key = if command == Command::Logs {
            "commandId"
        } else {
            "serviceId"
        };
        for (flag, key) in [
            ("--project", "projectId"),
            ("--recipe", "recipeId"),
            ("--service", service_key),
            ("--status", "status"),
            ("--health", "health"),
            ("--state", "state"),
            ("--target", "target"),
            ("--initiator", "initiator"),
            ("--cursor", "cursor"),
            ("--since", "since"),
            ("--contains", "contains"),
            ("--stream", "stream"),
        ] {
            if let Some(value) = flags.get(flag) {
                request.insert(key.into(), json!(value));
            }
        }
        if let Some(value) = flags.get("--name") {
            crate::application::service_name_filter(value)
                .map_err(|error| Failure::arguments(error.message))?;
            request.insert("name".into(), json!(value.trim()));
        }
        if let Some(value) = flags.get("--managed") {
            let managed = value
                .parse::<bool>()
                .map_err(|_| Failure::arguments("--managed accepts true or false"))?;
            request.insert("managed".into(), Value::Bool(managed));
        }
        if let Some(value) = flags.get("--fields") {
            let fields: Vec<_> = value.split(',').collect();
            if fields.iter().any(|field| {
                !matches!(
                    *field,
                    "id" | "instanceId"
                        | "commandId"
                        | "labId"
                        | "reuseAction"
                        | "name"
                        | "projectId"
                        | "status"
                        | "health"
                        | "ownership"
                        | "managed"
                )
            }) {
                return Err(Failure::arguments(
                    "--fields contains an unsupported service field",
                ));
            }
            request.insert("fields".into(), json!(fields));
        }
        if flags
            .get("--stream")
            .is_some_and(|stream| !matches!(stream.as_str(), "stdout" | "stderr" | "system"))
        {
            return Err(Failure::arguments(
                "--stream must be stdout, stderr or system",
            ));
        }
    }
    if let Some(lab) = flags.get("--lab") {
        request.insert("labId".into(), json!(lab));
    }
    if flags.contains_key("--resources") {
        request.insert("resources".into(), Value::Bool(true));
    }
    if flags.contains_key("--all-labs") {
        if flags.contains_key("--lab") || flags.contains_key("--cursor") {
            return Err(Failure::arguments(
                "--all-labs cannot be combined with --lab or --cursor",
            ));
        }
        request.insert("allLabs".into(), Value::Bool(true));
    }
    Ok(Options {
        command,
        arguments: request,
        connection,
        definition_input,
        wait,
        wait_ready,
        verbose,
    })
}

fn command_help(name: &str) -> Option<&'static str> {
    Some(match name {
        "control" => "Usage: handy control list [--json]\n       handy control ACTION (--file PATH | --stdin) [--confirm] [--json]\nUse the desktop owner's full agent control permission. List shows the exact allowed action names and their inputs. Provide one UTF-8 JSON object, up to 256 KiB. Pass --confirm only after the owner approves a destructive action.",
        "status" => "Usage: handy status [--json]\nReport session, revisions, service counts and active acquisitions.",
        "projects" => "Usage: handy projects list [--limit N] [--cursor CURSOR] [--json]",
        "recipes" => "Usage: handy recipes list [--limit N] [--cursor CURSOR] [--json]\n       handy recipes export (--recipe ID | --project ID) [--json]\n       handy recipes import preview (--input PATH | --stdin) [--reuse JSON] [--json]\n       handy recipes import apply --preview ID --session ID --config-revision N --request-id UUID [--json]\nExport returns the portable bundle and omissions. Preview shows required local bindings; apply leaves execution pending local review.",
        "services" => "Usage: handy services list [--lab ID | --all-labs] [--name TEXT] [--project ID] [--recipe ID] [--service ID] [--status STATUS] [--health HEALTH] [--managed [true|false]] [--fields FIELD,...] [--limit N] [--cursor CURSOR] [--json]",
        "activations" => "Usage: handy activations list [--limit N] [--cursor CURSOR] [--json]",
        "start" => "Usage: handy start (--project ID | --recipe ID | --service ID) [--lab ID] [--dry-run] [--session ID] [--request-id UUID] [--wait | --wait-for ready] [--timeout DURATION] [--verbose] [--json]\nDry runs preview the graph without acquiring it. JSON starts require --session and --request-id.",
        "wait" => "Usage: handy wait --activation ID --for ready [--lab ID] [--timeout DURATION] [--json]\nObserve readiness without changing activation claims.",
        "stop" => "Usage: handy stop --activation ID [--lab ID] [--session ID] [--request-id UUID] [--wait [--timeout DURATION]] [--verbose] [--json]\nJSON writes require both --session and --request-id. Releasing one activation preserves other claims.",
        "operation" => "Usage: handy operation get ID [--verbose] [--json]\n       handy operation wait ID [--timeout DURATION] [--verbose] [--json]\nBoth accept an operation ID or original request UUID. The default wait is 30s.",
        "operations" => "Usage: handy operations list [--state STATE] [--target ID] [--initiator ID] [--limit N] [--cursor CURSOR] [--json]",
        "logs" => "Usage: handy logs [--service ID] [--stream stdout|stderr|system] [--since TIME] [--contains TEXT] [--limit N] [--max-bytes N] [--cursor CURSOR] [--json]\nDefaults: 50 entries and 16 KiB. Limits: 1–1,000 entries and 1 KiB–1 MiB. Since accepts RFC 3339 or relative time, such as 5m. Use --contains=TEXT when TEXT starts with a dash.",
        "definitions" => "Usage: handy definitions inspect (--service ID | --recipe ID) [--json]\n       handy definitions validate (--file PATH | --stdin) [--json]\n       handy definitions preview (--file PATH | --stdin) [--json]\n       handy definitions apply --preview ID --session ID --config-revision N --request-id UUID [--json]\nInput is one JSON definition through a file or stdin, up to 256 KiB. Preview and apply require Allow definition edits.",
        "bindings" => "Usage: handy bindings list [--lab ID] [--service ID] [--json]\n       handy bindings inspect --binding ID [--lab ID] [--json]\n       handy bindings preview --instance ID [--binding ID] [--json]",
        "restart" => "Usage: handy restart --instance ID [--preview ID] [--session ID --request-id UUID] [--wait [--timeout DURATION]] [--json]",
        "switch" => "Usage: handy switch --instance ID --binding ID --preview ID [--session ID --request-id UUID] [--wait [--timeout DURATION]] [--json]",
        "labs" => "Usage: handy labs list [--json]\n       handy labs inspect [--lab ID] [--resources] [--json]\n       handy labs snapshot [--lab ID] [--json]\n       handy labs create --name NAME --session ID --request-id UUID\n       handy labs restore preview (--file PATH | --stdin)\n       handy labs restore apply --lab ID --preview UUID --session ID\nInspect returns the lab identity. Add --resources for a summary of recorded local resources. Use the desktop to review cleanup.",
        "images" => "Usage: handy images list|refresh --service ID [--lab ID] [--source ID] [--pr N] [--commit SHA] [--limit N] [--cursor CURSOR] [--json]\n       handy images preview --service ID [--lab ID] (--candidate ID | --restore) [--session ID] [--allow-pull] [--json]\n       handy images switch|restore --preview ID [--session ID --request-id UUID] [--wait [--timeout DURATION]] [--json]\nUse images discover --service ID --source ID [--lab ID] [--commit SHA] [--pr N] [--tag TAG] [--after-tag TAG] to query an approved publication source. Use images build preview (--file JSON | --stdin) to review an exact, credential-free local build. Supply the current session and a full lowercase commit ID from an approved clean worktree. Each Dockerfile stage must use FROM scratch. Approve and run from the desktop. Run images refresh explicitly to update the local catalog. List and preview include scoped connectivity and local-settings summaries when available. Approve local inputs for the exact image in the desktop. Image pulls require a preview with --allow-pull.",
        "resources" => "Usage: handy resources status|usage|policy [--lab ID] [--fields FIELD,...] [--json]\n       handy resources storage [--lab ID] [--engine-service ID] [--fields FIELD,...] [--json]\n       handy resources plan (--project ID | --recipe ID | --service ID) [--lab ID] [--fields FIELD,...] [--json]\n       handy resources preview (--file PATH | --stdin) [--json]\n       handy resources apply --preview ID --session ID --config-revision N --policy-revision N --request-id UUID [--json]\nPolicy preview and apply require Allow definition edits. Forecasts are advisory.",
        "integration" => "Usage: handy integration preview (--file PATH | --stdin) [--json]\nReview scoped deployment evidence, fixture data and host capacity.",
        "endpoints" => "Usage: handy endpoints list [--json]\n       handy endpoints inspect|observe --endpoint ID [--json]\nObservation sends a bounded HEAD request to a desktop-approved endpoint.",
        "mcp" => "Usage: handy mcp [--connection PATH]\nConnect an MCP client over standard input and output.",
        _ => return None,
    })
}

#[derive(Debug, Default)]
struct Reply {
    session: Option<String>,
    revision: Option<u64>,
    data: Value,
    include_null_data: bool,
}

impl Reply {
    fn read(value: Value) -> Result<Self, Failure> {
        let Value::Object(mut value) = value else {
            return Err(Failure::invalid_response());
        };
        let session = value
            .remove("sessionId")
            .and_then(|value| value.as_str().map(str::to_owned));
        let revision = value.remove("revision").and_then(|value| value.as_u64());
        let data = value.remove("data").unwrap_or(Value::Object(value));
        Ok(Self {
            session,
            revision,
            data,
            include_null_data: false,
        })
    }

    fn control(value: Value) -> Result<Self, Failure> {
        if !value.get("sessionId").is_some_and(Value::is_string) || value.get("data").is_none() {
            return Err(Failure::invalid_response());
        }
        let mut reply = Self::read(value)?;
        reply.include_null_data = true;
        Ok(reply)
    }

    fn receipt(value: Value, verbose: bool) -> Result<Self, Failure> {
        let mut reply = Self::read(value)?;
        let object = reply
            .data
            .as_object_mut()
            .ok_or_else(Failure::invalid_response)?;
        let id = object
            .remove("id")
            .or_else(|| object.remove("operationId"))
            .filter(Value::is_string)
            .ok_or_else(Failure::invalid_response)?;
        object.insert("operationId".into(), id);
        if !matches!(
            object.get("state").and_then(Value::as_str),
            Some("queued" | "running" | "succeeded" | "failed" | "partial" | "interrupted")
        ) {
            return Err(Failure::invalid_response());
        }
        if reply.session.is_none() {
            reply.session = object
                .get("runtimeSessionId")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        object.remove("originalIntent");
        if !verbose
            && matches!(
                object["state"].as_str(),
                Some("failed" | "partial" | "interrupted")
            )
        {
            if let Some(results) = object.get_mut("results").and_then(Value::as_array_mut) {
                results.retain(|result| {
                    matches!(result["outcome"].as_str(), Some("failed" | "blocked"))
                });
            }
        }
        Ok(reply)
    }

    fn operation_id(&self) -> Option<&str> {
        self.data["operationId"].as_str()
    }

    fn pending(&self) -> bool {
        matches!(self.data["state"].as_str(), Some("queued" | "running"))
    }

    fn object(self, ok: bool) -> Map<String, Value> {
        let mut envelope = Map::from_iter([("version".into(), json!(1)), ("ok".into(), json!(ok))]);
        if let Some(session) = self.session {
            envelope.insert("sessionId".into(), json!(session));
        }
        if let Some(revision) = self.revision {
            envelope.insert("revision".into(), json!(revision));
        }
        if self.include_null_data || !self.data.is_null() {
            envelope.insert("data".into(), self.data);
        }
        envelope
    }
}

#[derive(Debug)]
struct Failure {
    code: String,
    message: String,
    exit: i32,
    reply: Reply,
}

impl Failure {
    fn new(code: &str, message: impl Into<String>, exit: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit,
            reply: Reply::default(),
        }
    }

    fn arguments(message: impl Into<String>) -> Self {
        Self::new("INVALID_ARGUMENTS", message, 2)
    }

    fn invalid_response() -> Self {
        Self::new(
            "INVALID_RESPONSE",
            "Handy returned an invalid or unsupported response",
            1,
        )
    }

    fn disconnected() -> Self {
        Self::new("HANDY_UNAVAILABLE", "Handy is unavailable or the connection closed; reconnect and inspect the original request", 3)
    }

    fn wait_timeout() -> Self {
        Self::new(
            "WAIT_TIMEOUT",
            "The wait deadline expired; any accepted operation can still be running",
            6,
        )
    }

    fn tool(error: &Value) -> Self {
        let Some(code) = error["code"].as_str() else {
            return Self::invalid_response();
        };
        let Some(message) = error["message"].as_str() else {
            return Self::invalid_response();
        };
        let exit = match code {
            "INVALID_ARGUMENTS"
            | "INVALID_INTEGRATION_SCENARIO"
            | "VALIDATION_ERROR"
            | "INVALID_LIMIT"
            | "INVALID_ACTIVATION_ID"
            | "INVALID_INSTANCE_ID"
            | "BINDING_INVALID"
            | "INVALID_TARGET"
            | "INVALID_IMAGE_CANDIDATE"
            | "INVALID_ENDPOINT"
            | "RESOURCE_POLICY_INVALID"
            | "INVALID_CONNECTIVITY"
            | "CONTROL_CONFIRMATION_REQUIRED"
            | "INVALID_LOCAL_INPUTS"
            | "INVALID_LOCAL_DATA"
            | "INVALID_PORTABLE_JSON"
            | "UNSUPPORTED_PORTABLE_VERSION"
            | "PORTABLE_LIMIT_EXCEEDED"
            | "INVALID_BUNDLE_ID"
            | "DUPLICATE_BUNDLE_ID"
            | "INVALID_BUNDLE_REFERENCE"
            | "DUPLICATE_BUNDLE_REFERENCE"
            | "PORTABLE_GRAPH_CYCLE"
            | "UNSAFE_PORTABLE_FIELD"
            | "UNRELATED_PORTABLE_RECORD"
            | "INVALID_REGISTRY_SOURCE"
            | "BUILD_RECIPE_UNSUPPORTED"
            | "BUILD_ARCHIVE_INVALID"
            | "PREVIEW_REQUIRED"
            | "INVALID_REQUEST_ID"
            | "INVALID_FILTER"
            | "INVALID_LAB"
            | "EMPTY_TARGET"
            | "INVALID_SESSION_ID"
            | "INVALID_PREVIEW_ID"
            | "UNSAFE_IDENTIFIER"
            | "INVALID_CURSOR"
            | "LOG_BUDGET_TOO_SMALL"
            | "DEPENDENCY_GRAPH_INVALID"
            | "DEPENDENCY_CYCLE"
            | "UNSUPPORTED_FILTER" => 2,
            "READINESS_UNDEFINED" => 5,
            "ACCESS_REVOKED"
            | "MCP_ACCESS_DENIED"
            | "HANDY_UNAVAILABLE"
            | "RUNTIME_UNAVAILABLE"
            | "DEFINITION_EDITS_DISABLED"
            | "FULL_AGENT_CONTROL_DISABLED"
            | "EXECUTION_UNAPPROVED"
            | "DOCKER_UNAVAILABLE"
            | "LAB_NETWORK_UNAVAILABLE"
            | "LOCAL_INPUT_APPROVAL_REQUIRED"
            | "LOCAL_INPUT_UNAVAILABLE"
            | "LOCAL_GATEWAY_UNSUPPORTED"
            | "ENDPOINT_UNAVAILABLE"
            | "LAB_PORT_PROOF_UNSUPPORTED"
            | "ENDPOINT_REDIRECT"
            | "REGISTRY_UNAVAILABLE"
            | "REGISTRY_ACCESS_DENIED"
            | "PULL_APPROVAL_REQUIRED"
            | "BUILD_APPROVAL_REQUIRED" => 3,
            "ACTION_NOT_FOUND"
            | "STALE_SESSION"
            | "SESSION_CHANGED"
            | "STALE_REVISION"
            | "CONFIG_CONFLICT"
            | "RESOURCE_POLICY_CONFLICT"
            | "RESOURCE_LIMIT_UNSUPPORTED"
            | "LAB_ALIAS_CONFLICT"
            | "LOCAL_INPUT_CHANGED"
            | "LOCAL_DATA_FORMAT_CHANGED"
            | "LOCAL_GATEWAY_PORT_UNAVAILABLE"
            | "LOCAL_INPUTS_IN_USE"
            | "LOCAL_APPROVAL_CAPACITY"
            | "LAB_PEER_NOT_APPROVED"
            | "LAB_NETWORK_MEMBER_UNVERIFIED"
            | "LAB_NETWORK_CLEANUP_PENDING"
            | "LAB_NETWORK_MANIFEST_CONFLICT"
            | "IDEMPOTENCY_CONFLICT"
            | "ACTIVATION_INACTIVE"
            | "ACTIVATION_NOT_FOUND"
            | "OPERATION_NOT_FOUND"
            | "TARGET_NOT_FOUND"
            | "LAB_NOT_FOUND"
            | "PREVIEW_NOT_FOUND"
            | "PREVIEW_EXPIRED"
            | "DEFINITION_NOT_FOUND"
            | "NOT_FOUND"
            | "AMBIGUOUS_BINDING"
            | "BINDING_UNRESOLVED"
            | "LAB_TCP_PROBE_UNBOUND"
            | "BINDING_CHANGED"
            | "BINDING_NOT_FOUND"
            | "INSTANCE_NOT_OWNED"
            | "INSTANCE_NOT_RUNNING"
            | "INSTANCE_SHARED"
            | "IMAGE_UNAVAILABLE"
            | "IMAGE_PREVIEW_CHANGED"
            | "IMAGE_ALREADY_SELECTED"
            | "COMPOSE_PLATFORM_CONFLICT"
            | "PORTABLE_REUSE_CONFLICT"
            | "PORTABLE_IMPORT_CONFLICT"
            | "CONTAINER_BINDING_REQUIRED"
            | "ENDPOINT_NOT_FOUND"
            | "ENDPOINT_CHANGED"
            | "BUILD_SOURCE_UNVERIFIED"
            | "IMAGE_PROVENANCE_INVALID"
            | "IMAGE_PLATFORM_UNAVAILABLE"
            | "IMAGE_REVISION_AMBIGUOUS"
            | "IMAGE_DISCOVERY_LIMIT"
            | "SERVICE_IN_USE"
            | "RECIPE_IN_USE"
            | "OPERATION_IN_PROGRESS" => 4,
            "WAIT_TIMEOUT" => 6,
            _ => 1,
        };
        Self::new(code, message, exit)
    }

    fn with_reply(mut self, reply: Reply) -> Self {
        self.reply = reply;
        self
    }
}

type Client = RunningService<RoleClient, ()>;

async fn connect(path: PathBuf, deadline: Option<Instant>) -> Result<Client, Failure> {
    let limit = deadline.map_or(Instant::now() + SETUP_LIMIT, |deadline| {
        deadline.min(Instant::now() + SETUP_LIMIT)
    });
    match timeout_at(limit, async {
        let transport = ipc::connect(&path).await.map_err(|message| {
            if message.starts_with("MCP_ACCESS_DENIED") {
                Failure::new(
                    "MCP_ACCESS_DENIED",
                    "Local automation access was denied; review access in Handy",
                    3,
                )
            } else {
                Failure::disconnected()
            }
        })?;
        ().serve(transport)
            .await
            .map_err(|_| Failure::disconnected())
    })
    .await
    {
        Ok(result) => result,
        Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
            Err(Failure::wait_timeout())
        }
        Err(_) => Err(Failure::disconnected()),
    }
}

async fn call(
    client: &Client,
    tool: &str,
    args: Map<String, Value>,
    deadline: Option<Instant>,
) -> Result<Value, Failure> {
    let now = Instant::now();
    if deadline.is_some_and(|deadline| now >= deadline) {
        return Err(Failure::wait_timeout());
    }
    let limit = deadline.map_or(now + CALL_LIMIT, |deadline| deadline.min(now + CALL_LIMIT));
    let request = CallToolRequestParams::new(tool.to_owned()).with_arguments(args);
    match timeout_at(limit, client.call_tool(request)).await {
        Ok(Ok(response)) => {
            let value = response
                .structured_content
                .clone()
                .ok_or_else(Failure::invalid_response)?;
            if response.is_error == Some(true) {
                Err(Failure::tool(&value["error"]))
            } else {
                Ok(value)
            }
        }
        Ok(Err(
            ServiceError::TransportSend(_)
            | ServiceError::TransportClosed
            | ServiceError::Cancelled { .. },
        )) => Err(Failure::disconnected()),
        Ok(Err(_)) => Err(Failure::invalid_response()),
        Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
            Err(Failure::wait_timeout())
        }
        Err(_) => Err(Failure::new(
            "REQUEST_TIMEOUT",
            "Handy did not reply; inspect the original request before retrying",
            3,
        )),
    }
}

async fn wait(
    client: &Client,
    mut last: Reply,
    id: String,
    deadline: Instant,
    verbose: bool,
) -> Result<Reply, Failure> {
    while last.data.is_null() || last.pending() {
        if !last.data.is_null() {
            sleep_until((Instant::now() + WAIT_INTERVAL).min(deadline)).await;
        }
        let next = call(
            client,
            "handy_operation",
            Map::from_iter([("id".into(), json!(id))]),
            Some(deadline),
        )
        .await
        .and_then(|value| Reply::receipt(value, verbose));
        match next {
            Ok(reply) => last = reply,
            Err(error) => return Err(error.with_reply(last)),
        }
    }
    if last.data["state"] == "succeeded" {
        Ok(last)
    } else {
        let error = &last.data["error"];
        let code = error["code"].as_str().unwrap_or("OPERATION_FAILED");
        let message = error["message"]
            .as_str()
            .unwrap_or("The operation did not succeed");
        Err(Failure::new(code, message, 5).with_reply(last))
    }
}

async fn observe_readiness(
    client: &Client,
    arguments: Map<String, Value>,
    mut last: Reply,
    deadline: Instant,
) -> Result<Reply, Failure> {
    loop {
        let result = match call(
            client,
            "handy_activation_readiness",
            arguments.clone(),
            Some(deadline),
        )
        .await
        .and_then(Reply::read)
        {
            Ok(result) => result,
            Err(error) => return Err(error.with_reply(last)),
        };
        if last.session.is_some() && result.session != last.session {
            return Err(Failure::new(
                "SESSION_CHANGED",
                "Handy restarted during the readiness wait",
                4,
            )
            .with_reply(last));
        }
        if last.data.is_null() || last.operation_id().is_none() {
            last.data = result.data.clone();
        } else {
            last.data["readiness"] = result.data["readiness"].clone();
            last.data["readinessState"] = result.data["state"].clone();
            if !result.data["operationState"].is_null() {
                last.data["state"] = result.data["operationState"].clone();
            }
        }
        last.session = result.session;
        match result.data["state"].as_str() {
            Some("ready") => return Ok(last),
            Some("failed") => {
                let error = &result.data["error"];
                return Err(Failure::new(
                    error["code"].as_str().unwrap_or("READINESS_FAILED"),
                    error["message"]
                        .as_str()
                        .unwrap_or("The activation is not ready"),
                    5,
                )
                .with_reply(last));
            }
            Some("waiting") => {}
            _ => return Err(Failure::invalid_response().with_reply(last)),
        }
        sleep_until((Instant::now() + WAIT_INTERVAL).min(deadline)).await;
    }
}

async fn execute(options: Options) -> Result<Reply, Failure> {
    let Options {
        command,
        mut arguments,
        connection,
        definition_input,
        wait: wait_duration,
        wait_ready,
        verbose,
    } = options;
    if let Some(input) = definition_input {
        if command == Command::Control {
            arguments.insert("input".into(), Value::Object(input.read()?));
        } else if command == Command::RecipeImportPreview {
            let json = String::from_utf8(input.read_bytes()?)
                .map_err(|_| Failure::arguments("Provide UTF-8 portable recipe JSON"))?;
            serde_json::from_str::<Map<String, Value>>(&json)
                .map_err(|_| Failure::arguments("Provide one portable recipe JSON object"))?;
            arguments.insert("bundleJson".into(), Value::String(json));
        } else {
            arguments = input.read()?;
        }
    }
    let deadline = wait_duration.map(|duration| Instant::now() + duration);
    let connection = match connection {
        Some(path) => path,
        None => ipc::data_directory()
            .map_err(|_| Failure::disconnected())?
            .join("ipc/connection.json"),
    };
    let client = connect(connection, deadline).await?;

    if command == Command::Wait {
        let id = arguments["id"].as_str().unwrap().to_owned();
        return wait(&client, Reply::default(), id, deadline.unwrap(), verbose).await;
    }

    if command == Command::ActivationReadiness {
        let mut initial = Reply::default();
        initial.data = json!({"activationId": arguments["activationId"]});
        return observe_readiness(&client, arguments, initial, deadline.unwrap()).await;
    }
    let readiness_lab = arguments.get("labId").cloned();
    let mut recovery = Reply::default();
    if command.writes() || command == Command::ImagePreview {
        if !arguments.contains_key("expectedSessionId") {
            let status = call(
                &client,
                "handy_health",
                Map::from_iter([("compact".into(), Value::Bool(true))]),
                deadline,
            )
            .await?;
            let session = Reply::read(status)?
                .session
                .ok_or_else(Failure::invalid_response)?;
            arguments.insert("expectedSessionId".into(), json!(session));
        }
        recovery.session = arguments["expectedSessionId"].as_str().map(str::to_owned);
        recovery.data = json!({"requestId": arguments["requestId"]});
        for key in ["activationId", "instanceId", "previewId"] {
            if let Some(value) = arguments.get(key) {
                recovery.data[key] = value.clone();
            }
        }
    }

    if matches!(
        command,
        Command::DefinitionApply | Command::RecipeImportApply | Command::ResourcesApply
    ) {
        recovery.session = arguments["expectedSessionId"].as_str().map(str::to_owned);
        recovery.data =
            json!({"requestId": arguments["requestId"], "previewId": arguments["previewId"]});
    }
    let result = match call(&client, command.tool(), arguments, deadline).await {
        Ok(result) => result,
        Err(error)
            if (command.writes()
                || matches!(
                    command,
                    Command::DefinitionApply | Command::RecipeImportApply | Command::ResourcesApply
                ))
                && (matches!(error.exit, 3 | 6)
                    || matches!(
                        error.code.as_str(),
                        "INVALID_RESPONSE"
                            | "RECEIPT_DURABILITY_UNCERTAIN"
                            | "CONFIG_DURABILITY_UNCERTAIN"
                            | "RESOURCE_POLICY_DURABILITY_UNCERTAIN"
                    )) =>
        {
            return Err(error.with_reply(recovery))
        }
        Err(error) => return Err(error),
    };
    if command == Command::Control {
        return Reply::control(result);
    }
    if !(command.writes() || command == Command::Get) {
        let reply = Reply::read(result).map_err(|error| {
            if matches!(
                command,
                Command::DefinitionApply | Command::RecipeImportApply | Command::ResourcesApply
            ) {
                error.with_reply(recovery)
            } else {
                error
            }
        })?;
        if command == Command::Status
            && (reply.session.is_none()
                || reply.revision.is_none()
                || !reply.data["configRevision"].is_u64())
        {
            return Err(Failure::invalid_response());
        }
        return Ok(reply);
    }
    let receipt = Reply::receipt(result, verbose).map_err(|error| error.with_reply(recovery))?;
    if let Some(deadline) = deadline {
        if wait_ready {
            let activation = receipt.data["activationId"]
                .as_str()
                .ok_or_else(Failure::invalid_response)?;
            let mut scope = Map::from_iter([("activationId".into(), json!(activation))]);
            if let Some(lab) = readiness_lab {
                scope.insert("labId".into(), lab);
            }
            observe_readiness(&client, scope, receipt, deadline).await
        } else {
            let id = receipt.operation_id().unwrap().to_owned();
            wait(&client, receipt, id, deadline, verbose).await
        }
    } else {
        Ok(receipt)
    }
}

fn output(result: Result<Reply, Failure>, machine: bool) -> i32 {
    match result {
        Ok(reply) => {
            if machine {
                println!("{}", Value::Object(reply.object(true)));
            } else if let Some(text) = reply.data.as_str() {
                println!("{text}");
            } else {
                println!("{}", reply.data);
            }
            0
        }
        Err(failure) => {
            let Failure {
                code,
                message,
                exit,
                reply,
            } = failure;
            if machine {
                let mut object = reply.object(false);
                object.insert("error".into(), json!({"code": code, "message": message}));
                println!("{}", Value::Object(object));
            } else {
                eprintln!("{code}: {message}");
                if let Some(session) = reply.session {
                    eprintln!("Session {session}");
                }
                if !reply.data.is_null() {
                    eprintln!("{}", reply.data);
                }
            }
            exit
        }
    }
}

/// Returns the exit code for a CLI invocation. GUI launches and the legacy MCP
/// bridge remain with the existing native entry point.
pub fn run(args: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let args: Vec<_> = args.into_iter().collect();
    if args.is_empty()
        || cfg!(target_os = "macos")
            && args.len() == 1
            && args[0].to_string_lossy().starts_with("-psn_")
        || args.first().is_some_and(|arg| arg == "mcp")
            && !args.iter().any(|arg| arg == "--help" || arg == "-h")
    {
        return None;
    }

    let machine = args.iter().any(|arg| arg == "--json");
    let mut command_args = Vec::new();
    let mut args = args.into_iter();
    let mut connection = None;
    while let Some(arg) = args.next() {
        if arg == "--json" {
            continue;
        }
        if arg == "--connection" {
            let path = args
                .next()
                .filter(|path| !path.is_empty() && !path.to_string_lossy().starts_with("--"));
            if connection.is_some() || path.is_none() {
                return Some(output(
                    Err(Failure::arguments("Provide one --connection PATH")),
                    machine,
                ));
            }
            connection = path.map(PathBuf::from);
        } else {
            command_args.push(arg);
        }
    }
    let first = command_args
        .first()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if command_args.len() == 1 && matches!(first, "--version" | "-V") {
        return Some(output(
            Ok(Reply {
                data: json!(concat!("Handy ", env!("CARGO_PKG_VERSION"))),
                ..Reply::default()
            }),
            machine,
        ));
    }
    if command_args
        .iter()
        .any(|arg| arg == "--help" || arg == "-h")
    {
        let text = if matches!(first, "--help" | "-h") {
            Some(HELP)
        } else {
            command_help(first)
        };
        return Some(output(
            text.map(|text| Reply {
                data: json!(text),
                ..Reply::default()
            })
            .ok_or_else(|| Failure::arguments("Unknown Handy command. Run handy --help.")),
            machine,
        ));
    }
    let result = parse(command_args.into_iter(), connection, machine).and_then(|options| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| {
                Failure::new(
                    "RUNTIME_ERROR",
                    "Could not initialize the automation client",
                    1,
                )
            })?;
        runtime.block_on(execute(options))
    });
    Some(output(result, machine))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_requires_an_exact_action_and_one_json_input_source() {
        let args = |parts: &[&str]| parse(parts.iter().map(OsString::from), None, true);
        let discovery = args(&["control", "list"]).unwrap();
        assert_eq!(discovery.command.tool(), "handy_control");
        assert_eq!(
            Value::Object(discovery.arguments),
            json!({"action": "list", "input": {}})
        );
        assert!(discovery.definition_input.is_none());

        let action = args(&["control", "get_snapshot", "--stdin"]).unwrap();
        assert_eq!(action.command.tool(), "handy_control");
        assert_eq!(
            Value::Object(action.arguments),
            json!({"action": "get_snapshot"})
        );
        assert!(matches!(action.definition_input, Some(JsonInput::Stdin)));
        let confirmed = args(&[
            "control",
            "delete_project",
            "--file",
            "fixture.json",
            "--confirm",
        ])
        .unwrap();
        assert_eq!(
            Value::Object(confirmed.arguments),
            json!({"action": "delete_project", "confirm": true})
        );
        assert!(matches!(
            confirmed.definition_input,
            Some(JsonInput::File(_))
        ));
        for invalid in [
            &[],
            &["list", "--stdin"][..],
            &["list", "--confirm"][..],
            &["get_snapshot"][..],
            &["GetSnapshot", "--stdin"][..],
            &["get_snapshot", "--file", "--stdin"][..],
            &["get_snapshot", "--file", "fixture.json", "--stdin"][..],
            &["delete_project", "--stdin", "--confirm=true"][..],
            &["get_snapshot", "{\"labId\":\"default\"}"][..],
        ] {
            let command = ["control"].into_iter().chain(invalid.iter().copied());
            assert!(parse(command.map(OsString::from), None, true).is_err());
        }
        assert!(command_help("control").unwrap().contains("control list"));
    }

    #[test]
    fn control_preserves_exact_desktop_result_with_standard_json_envelope() {
        for data in [
            json!(null),
            json!(72),
            json!(["item"]),
            json!({"sessionId": "inner", "revision": 2}),
        ] {
            let reply = Reply::control(json!({"sessionId": "outer", "data": data})).unwrap();
            let machine = reply.object(true);
            assert_eq!(machine["sessionId"], "outer");
            assert_eq!(machine.get("data"), Some(&data));
        }
        assert!(Reply::control(json!({"sessionId": "outer"})).is_err());
    }

    #[test]
    fn service_discovery_name_filter_is_scoped_and_bounded() {
        let scoped = parse(
            [
                "services",
                "list",
                "--lab",
                "fixture",
                "--name",
                "  Shared API  ",
            ]
            .into_iter()
            .map(OsString::from),
            None,
            true,
        )
        .unwrap();
        assert_eq!(scoped.command.tool(), "handy_list_services");
        assert_eq!(scoped.arguments["labId"], "fixture");
        assert_eq!(scoped.arguments["name"], "Shared API");
        for name in [
            " ".into(),
            "bad
query"
                .into(),
            "é".repeat(129),
        ] {
            assert!(parse(
                ["services", "list", "--name", name.as_str()]
                    .into_iter()
                    .map(OsString::from),
                None,
                true,
            )
            .is_err());
        }
    }

    #[test]
    fn lab_inspect_resource_flag_is_opt_in() {
        let legacy = parse(
            ["labs", "inspect", "--lab", "fixture"]
                .into_iter()
                .map(OsString::from),
            None,
            true,
        )
        .unwrap();
        assert_eq!(legacy.command.tool(), "handy_lab_inspect");
        assert_eq!(Value::Object(legacy.arguments), json!({"labId": "fixture"}));

        let scoped = parse(
            ["labs", "inspect", "--lab", "fixture", "--resources"]
                .into_iter()
                .map(OsString::from),
            None,
            true,
        )
        .unwrap();
        assert_eq!(scoped.command.tool(), "handy_lab_inspect");
        assert_eq!(
            Value::Object(scoped.arguments),
            json!({"labId": "fixture", "resources": true})
        );

        for args in [
            ["labs", "snapshot", "--resources"],
            ["labs", "inspect", "--resources=false"],
        ] {
            assert!(parse(args.into_iter().map(OsString::from), None, true).is_err());
        }
        assert!(command_help("labs").unwrap().contains("--resources"));
    }
}
