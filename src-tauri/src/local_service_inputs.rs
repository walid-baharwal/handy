//! Review and materialize the local inputs of a single approved container generation.
use crate::execution_bindings::docker_settings::valid_env_key;
use crate::security::{looks_sensitive_key, Environment};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_VALUE_BYTES: usize = 16 * 1024;
const MAX_INPUTS: usize = 32;
const ACCESS_KEY: &str = "AWS_ACCESS_KEY_ID";
const SECRET_KEY: &str = "AWS_SECRET_ACCESS_KEY";

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalServiceInputs {
    pub files: Vec<LocalConfigFile>,
    pub environment: Vec<LocalEnvironment>,
    pub secrets: Vec<LocalSecretBinding>,
    pub local_endpoint: Option<LocalTestEndpoint>,
}

impl fmt::Debug for LocalServiceInputs {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("LocalServiceInputs")
            .field("files", &self.files.len())
            .field("environment", &self.environment.len())
            .field("secrets", &self.secrets.len())
            .field("local_endpoint", &self.local_endpoint.is_some())
            .finish()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalConfigFile {
    pub source: PathBuf,
    pub target: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalEnvironment {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalSecretBinding {
    pub name: String,
    pub reference: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub allow_environment: bool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalTestEndpoint {
    pub url: String,
    pub region: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrozenLocalInputs {
    settings: LocalServiceInputs,
    files: Vec<ConfigIdentity>,
    endpoint_alias: Option<String>,
}

impl fmt::Debug for FrozenLocalInputs {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_tuple("FrozenLocalInputs")
            .field(&self.settings)
            .finish()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigIdentity {
    device: u64,
    inode: u64,
    digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalInputError {
    InvalidSettings,
    EndpointNotApproved,
    ConfigurationUnavailable,
    ConfigurationChanged,
    SecretUnavailable,
    PrivateStorageUnavailable,
}

impl fmt::Display for LocalInputError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::InvalidSettings => {
                "Local service settings contain invalid or conflicting inputs."
            }
            Self::EndpointNotApproved => {
                "Select an approved same-lab test endpoint with explicit synthetic credentials."
            }
            Self::ConfigurationUnavailable => {
                "An approved regular configuration file is unavailable."
            }
            Self::ConfigurationChanged => {
                "A reviewed configuration file changed. Review the service settings again."
            }
            Self::SecretUnavailable => "An approved private reference is missing or invalid.",
            Self::PrivateStorageUnavailable => {
                "Handy could not create private service input storage on this platform."
            }
        })
    }
}

impl std::error::Error for LocalInputError {}

impl LocalServiceInputs {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.environment.is_empty()
            && self.secrets.is_empty()
            && self.local_endpoint.is_none()
    }

    pub fn freeze(
        &self,
        approved_aliases: &[String],
    ) -> Result<FrozenLocalInputs, LocalInputError> {
        let endpoint_alias = self.validate()?;
        if endpoint_alias
            .as_ref()
            .is_some_and(|alias| !approved_aliases.contains(alias))
        {
            return Err(LocalInputError::EndpointNotApproved);
        }
        let files = self
            .files
            .iter()
            .map(|mount| read_config(&mount.source).map(|(identity, _)| identity))
            .collect::<Result<_, _>>()?;
        Ok(FrozenLocalInputs {
            settings: self.clone(),
            files,
            endpoint_alias,
        })
    }

    fn validate(&self) -> Result<Option<String>, LocalInputError> {
        if self.files.len() + self.environment.len() + self.secrets.len() > MAX_INPUTS {
            return Err(LocalInputError::InvalidSettings);
        }

        let mut targets = BTreeSet::new();
        let mut env_names = BTreeSet::new();
        for mount in &self.files {
            if !mount.source.is_absolute() || !insert_target(&mut targets, &mount.target) {
                return Err(LocalInputError::InvalidSettings);
            }
        }
        for entry in &self.environment {
            if !valid_env_key(&entry.name)
                || !valid_env_value(&entry.value)
                || looks_sensitive_key(&entry.name)
                || !env_names.insert(entry.name.as_str())
            {
                return Err(LocalInputError::InvalidSettings);
            }
        }
        for secret in &self.secrets {
            if !valid_env_name(&secret.name) || !valid_env_name(&secret.reference) {
                return Err(LocalInputError::InvalidSettings);
            }
            match (&secret.target, secret.allow_environment) {
                (Some(target), false) if insert_target(&mut targets, target) => {}
                (None, true)
                    if valid_env_key(&secret.name) && env_names.insert(secret.name.as_str()) => {}
                _ => return Err(LocalInputError::InvalidSettings),
            }
        }
        self.local_endpoint
            .as_ref()
            .map(|endpoint| {
                if [
                    "AWS_ENDPOINT_URL",
                    "AWS_ENDPOINT_URL_SECRETS_MANAGER",
                    "AWS_DEFAULT_REGION",
                    "AWS_REGION",
                    "AWS_EC2_METADATA_DISABLED",
                    "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
                    "AWS_CONFIG_FILE",
                    "AWS_SHARED_CREDENTIALS_FILE",
                    "AWS_PROFILE",
                    "AWS_DEFAULT_PROFILE",
                    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
                    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                    "AWS_WEB_IDENTITY_TOKEN_FILE",
                ]
                .iter()
                .any(|name| env_names.contains(name))
                    || [ACCESS_KEY, SECRET_KEY].iter().any(|name| {
                        !self.secrets.iter().any(|secret| {
                            secret.name == *name
                                && secret.allow_environment
                                && secret.reference.starts_with("HANDY_TEST_")
                        })
                    })
                {
                    return Err(LocalInputError::EndpointNotApproved);
                }
                endpoint.alias()
            })
            .transpose()
    }
}

impl LocalTestEndpoint {
    fn alias(&self) -> Result<String, LocalInputError> {
        let url = url::Url::parse(&self.url).map_err(|_| LocalInputError::EndpointNotApproved)?;
        let alias = url.host_str().ok_or(LocalInputError::EndpointNotApproved)?;
        let port = url
            .port_or_known_default()
            .ok_or(LocalInputError::EndpointNotApproved)?;
        let explicit = format!("{}://{alias}:{port}", url.scheme());
        if !matches!(url.scheme(), "http" | "https")
            || port == 0
            || !crate::execution_bindings::docker_network::valid_alias(alias)
            || self.url != explicit
            || self.region.is_empty()
            || self.region.len() > 32
            || !self
                .region
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(LocalInputError::EndpointNotApproved);
        }
        Ok(alias.to_string())
    }
}

impl FrozenLocalInputs {
    pub fn revalidate_files(&self) -> Result<(), LocalInputError> {
        self.read_files().map(|_| ())
    }

    fn read_files(&self) -> Result<Vec<Vec<u8>>, LocalInputError> {
        if self.files.len() != self.settings.files.len() {
            return Err(LocalInputError::ConfigurationChanged);
        }
        self.settings
            .files
            .iter()
            .zip(&self.files)
            .map(|(mount, approved)| {
                let (identity, contents) = read_config(&mount.source)?;
                if &identity != approved {
                    return Err(LocalInputError::ConfigurationChanged);
                }
                Ok(contents)
            })
            .collect()
    }

    pub fn resolve(
        &self,
        profile: &Path,
        environment: &Environment,
    ) -> Result<ResolvedLocalInputs, LocalInputError> {
        if self.settings.validate()? != self.endpoint_alias {
            return Err(LocalInputError::EndpointNotApproved);
        }
        let files = self.read_files()?;
        let mut resolved = ResolvedLocalInputs {
            mounts: Vec::new(),
            directory: None,
            secrets: Vec::new(),
            environment: self
                .settings
                .environment
                .iter()
                .map(|entry| (entry.name.clone(), entry.value.clone()))
                .collect(),
        };
        if !self.settings.is_empty() {
            resolved.directory = Some(PrivateDirectory::create(profile)?);
        }
        for (mount, contents) in self.settings.files.iter().zip(files) {
            resolved.add_mount(&mount.target, &contents)?;
        }
        for secret in &self.settings.secrets {
            let value = environment
                .values
                .get(OsStr::new(&secret.reference))
                .and_then(|entry| entry.to_str())
                .filter(|entry| {
                    !entry.is_empty() && entry.len() <= MAX_VALUE_BYTES && !entry.contains('\0')
                })
                .ok_or(LocalInputError::SecretUnavailable)?;
            if self.endpoint_alias.is_some()
                && matches!(secret.name.as_str(), ACCESS_KEY | SECRET_KEY)
                && (!value.starts_with("handy-test-")
                    || value.len() < 12
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
            {
                return Err(LocalInputError::SecretUnavailable);
            }
            if let Some(target) = &secret.target {
                resolved.add_mount(target, value.as_bytes())?;
            } else {
                if !valid_env_value(value) {
                    return Err(LocalInputError::SecretUnavailable);
                }
                resolved
                    .environment
                    .insert(secret.name.clone(), value.to_string());
            }
            resolved.secrets.push(value.into());
        }
        if let Some(endpoint) = &self.settings.local_endpoint {
            resolved.environment.extend([
                ("AWS_ENDPOINT_URL".into(), endpoint.url.clone()),
                (
                    "AWS_ENDPOINT_URL_SECRETS_MANAGER".into(),
                    endpoint.url.clone(),
                ),
                ("AWS_REGION".into(), endpoint.region.clone()),
                ("AWS_DEFAULT_REGION".into(), endpoint.region.clone()),
                ("AWS_EC2_METADATA_DISABLED".into(), "true".into()),
                ("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS".into(), "false".into()),
            ]);
        }
        Ok(resolved)
    }
}

pub struct ResolvedFileMount {
    pub source: PathBuf,
    pub target: String,
}

/// Generation-owned state. The mounts remain available until exact cleanup concludes.
pub struct ResolvedLocalInputs {
    mounts: Vec<ResolvedFileMount>,
    directory: Option<PrivateDirectory>,
    secrets: Vec<OsString>,
    environment: BTreeMap<String, String>,
}

impl ResolvedLocalInputs {
    pub fn file_mounts(&self) -> &[ResolvedFileMount] {
        &self.mounts
    }

    pub fn environment_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.environment.keys().map(String::as_str)
    }

    pub fn redactor(&self, parent: &Environment) -> Environment {
        Environment::from_values(parent.values.clone()).with_additional_secrets(self.secrets.iter())
    }

    pub fn docker_env_file(&self) -> Result<Option<TransientEnvFile>, LocalInputError> {
        if self.environment.is_empty() {
            return Ok(None);
        }
        let directory = self
            .directory
            .as_ref()
            .ok_or(LocalInputError::PrivateStorageUnavailable)?;
        let path = directory
            .0
            .join(format!("env-{}", uuid::Uuid::new_v4().simple()));
        let transient = TransientEnvFile(path);
        let mut file = private_file(transient.path(), false)?;
        for (key, value) in &self.environment {
            writeln!(file, "{key}={value}")
                .map_err(|_| LocalInputError::PrivateStorageUnavailable)?;
        }
        Ok(Some(transient))
    }

    fn add_mount(&mut self, target: &str, contents: &[u8]) -> Result<(), LocalInputError> {
        let directory = self
            .directory
            .as_ref()
            .ok_or(LocalInputError::PrivateStorageUnavailable)?;
        let source = directory.0.join(format!("file-{}", self.mounts.len()));
        let mut file = private_file(&source, true)?;
        file.write_all(contents)
            .map_err(|_| LocalInputError::PrivateStorageUnavailable)?;
        self.mounts.push(ResolvedFileMount {
            source,
            target: target.to_string(),
        });
        Ok(())
    }
}

pub struct TransientEnvFile(PathBuf);

impl TransientEnvFile {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TransientEnvFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    #[cfg(unix)]
    fn create(profile: &Path) -> Result<Self, LocalInputError> {
        use std::os::unix::fs::DirBuilderExt;
        let profile = profile
            .canonicalize()
            .map_err(|_| LocalInputError::PrivateStorageUnavailable)?;
        let path = profile.join(format!("service-inputs-{}", uuid::Uuid::new_v4().simple()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| LocalInputError::PrivateStorageUnavailable)?;
        Ok(Self(path))
    }

    #[cfg(not(unix))]
    fn create(_: &Path) -> Result<Self, LocalInputError> {
        Err(LocalInputError::PrivateStorageUnavailable)
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn private_file(path: &Path, mounted: bool) -> Result<File, LocalInputError> {
    use std::os::unix::fs::OpenOptionsExt;
    // Host traversal is restricted by the private directory. A non-root
    // container user can read the resulting read-only bind mount.
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(if mounted { 0o444 } else { 0o600 })
        .open(path)
        .map_err(|_| LocalInputError::PrivateStorageUnavailable)
}

#[cfg(not(unix))]
fn private_file(_: &Path, _: bool) -> Result<File, LocalInputError> {
    Err(LocalInputError::PrivateStorageUnavailable)
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 128
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn valid_env_value(value: &str) -> bool {
    value.len() <= MAX_VALUE_BYTES && !value.bytes().any(|byte| matches!(byte, 0 | b'\n' | b'\r'))
}

fn insert_target<'a>(targets: &mut BTreeSet<&'a str>, target: &'a str) -> bool {
    let Some(path) = target.strip_prefix('/') else {
        return false;
    };
    target.len() <= 256
        && path.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
        && !matches!(path.split('/').next(), Some("dev" | "proc" | "sys"))
        && !targets
            .iter()
            .any(|existing| paths_overlap(existing, target))
        && targets.insert(target)
}

pub fn paths_overlap(left: &str, right: &str) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|part| part.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|part| part.starts_with('/'))
}

#[cfg(unix)]
fn read_config(path: &Path) -> Result<(ConfigIdentity, Vec<u8>), LocalInputError> {
    use std::os::unix::fs::MetadataExt;
    let file = open_config(path)?;
    let before = file
        .metadata()
        .map_err(|_| LocalInputError::ConfigurationUnavailable)?;
    if !before.is_file() || before.len() > MAX_CONFIG_BYTES {
        return Err(LocalInputError::ConfigurationUnavailable);
    }
    let mut contents = Vec::new();
    (&file)
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| LocalInputError::ConfigurationUnavailable)?;
    let after = file
        .metadata()
        .map_err(|_| LocalInputError::ConfigurationUnavailable)?;
    if contents.len() as u64 != before.len()
        || before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(LocalInputError::ConfigurationChanged);
    }
    Ok((
        ConfigIdentity {
            device: before.dev(),
            inode: before.ino(),
            digest: Sha256::digest(&contents).into(),
        },
        contents,
    ))
}

#[cfg(unix)]
fn open_config(path: &Path) -> Result<File, LocalInputError> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    let bad = LocalInputError::ConfigurationUnavailable;
    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) || components.peek().is_none() {
        return Err(bad);
    }
    let mut opened = File::open("/").map_err(|_| bad)?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(bad);
        };
        let name = CString::new(name.as_bytes()).map_err(|_| bad)?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if components.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // Resolve each step through its already-open parent. Neither a final
        // symlink nor a symlink substituted for an ancestor can be followed.
        let fd = unsafe { libc::openat(opened.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(bad);
        }
        // openat returned a new descriptor owned by this File.
        opened = unsafe { File::from_raw_fd(fd) };
    }
    Ok(opened)
}

#[cfg(not(unix))]
fn read_config(_: &Path) -> Result<(ConfigIdentity, Vec<u8>), LocalInputError> {
    Err(LocalInputError::ConfigurationUnavailable)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn reviewed_files_fail_if_replaced_and_dont_follow_symlinks() {
        let base = PrivateDirectory::create(&std::env::temp_dir()).unwrap();
        let source = base.0.join("configuration");
        let spare = base.0.join("replacement");
        fs::write(&source, "same content").unwrap();
        let settings = LocalServiceInputs {
            files: vec![LocalConfigFile {
                source: source.clone(),
                target: "/app/settings".into(),
            }],
            ..Default::default()
        };
        let frozen = settings.freeze(&[]).unwrap();
        fs::write(&spare, "same content").unwrap();
        fs::rename(&spare, &source).unwrap();
        assert_eq!(
            frozen.revalidate_files(),
            Err(LocalInputError::ConfigurationChanged)
        );

        fs::rename(&source, &spare).unwrap();
        std::os::unix::fs::symlink(&spare, &source).unwrap();
        assert_eq!(
            settings.freeze(&[]).unwrap_err(),
            LocalInputError::ConfigurationUnavailable
        );
    }

    #[test]
    fn resolves_only_explicit_synthetic_endpoint_credentials_and_disposes_mounts() {
        use std::os::unix::fs::PermissionsExt;
        let base = PrivateDirectory::create(&std::env::temp_dir()).unwrap();
        let settings = LocalServiceInputs {
            secrets: vec![
                LocalSecretBinding {
                    name: ACCESS_KEY.into(),
                    reference: "HANDY_TEST_KEY".into(),
                    target: None,
                    allow_environment: true,
                },
                LocalSecretBinding {
                    name: SECRET_KEY.into(),
                    reference: "HANDY_TEST_SECRET".into(),
                    target: None,
                    allow_environment: true,
                },
                LocalSecretBinding {
                    name: "PRIVATE".into(),
                    reference: "LOCAL_REFERENCE".into(),
                    target: Some("/app/private".into()),
                    allow_environment: false,
                },
            ],
            local_endpoint: Some(LocalTestEndpoint {
                url: "http://test-emulator:4566".into(),
                region: "us-east-1".into(),
            }),
            ..Default::default()
        };
        assert_eq!(
            settings.freeze(&[]).unwrap_err(),
            LocalInputError::EndpointNotApproved
        );
        let frozen = settings.freeze(&["test-emulator".into()]).unwrap();
        let parent = Environment::from_values(BTreeMap::from([
            ("HANDY_TEST_KEY".into(), "handy-test-access".into()),
            ("HANDY_TEST_SECRET".into(), "handy-test-password".into()),
            ("LOCAL_REFERENCE".into(), "one\ntwo".into()),
        ]));
        assert!(matches!(
            frozen.resolve(&base.0, &Environment::from_values(BTreeMap::new())),
            Err(LocalInputError::SecretUnavailable)
        ));

        let resolved = frozen.resolve(&base.0, &parent).unwrap();
        let path = resolved.file_mounts()[0].source.clone();
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo");
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(resolved.redactor(&parent).redact("one"), "[redacted]");
        {
            let env_file = resolved.docker_env_file().unwrap().unwrap();
            let file_path = env_file.path().to_owned();
            let contents = fs::read_to_string(&file_path).unwrap();
            assert!(
                contents.contains("AWS_ENDPOINT_URL_SECRETS_MANAGER=http://test-emulator:4566\n")
            );
            assert!(!contents.contains("LOCAL_REFERENCE"));
            drop(env_file);
            assert!(!file_path.exists());
        }
        drop(resolved);
        assert!(!path.exists());

        let exported = serde_json::to_string(&frozen).unwrap();
        assert!(!exported.contains("handy-test-password"));
        assert!(!format!("{frozen:?}").contains("LOCAL_REFERENCE"));
    }
}
