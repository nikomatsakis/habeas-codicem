//! Durable, per-invocation authoring history. Sequence numbers are allocated under
//! the same lock as the append, including when several assessments finish together.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn finding_id(run: &str, correction: &Value) -> String {
    let mut canonical = correction.clone();
    canonical.sort_all_objects();
    fingerprint(&serde_json::to_vec(&(run, canonical)).expect("JSON finding"))
}

pub(super) fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Writer {
    file: File,
    seq: u64,
    attempts: u64,
    failure: Option<String>,
    by_run: HashMap<String, Vec<u64>>,
}

// {impl}`requirements.authoring.history.storage.access`
// :::{cite} habeas:coverage
// This function applies an NTFS access control list through Windows PowerShell.
// The Windows build of the request-history integration test checks effective access
// on the directory and file. Unix builds compile and exercise the POSIX permission
// path, so they cannot produce an execution count for this function.
// :::
#[cfg(windows)]
fn restrict_history_directory(path: &Path) -> io::Result<()> {
    // Resolve identities by SID so localized account names work. Protect the
    // directory before creating a request file. New files inherit this DACL.
    let script = r#"
$ErrorActionPreference = 'Stop'
$path = $env:HABEAS_HISTORY_DIRECTORY
$user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$acl = Get-Acl -LiteralPath $path
$acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$user)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", 'Access')
Set-Acl -LiteralPath $path -AclObject $acl
"#;
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?;
    let powershell =
        PathBuf::from(system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let output = std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("HABEAS_HISTORY_DIRECTORY", path)
        .output()
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct History {
    writer: Arc<Mutex<Writer>>,
    observations: Arc<Mutex<Observations>>,
    secrets: Arc<Mutex<Vec<String>>>,
    pub path: PathBuf,
    pub id: String,
    pub full: bool,
}

// {impl}`requirements.authoring.history`
// {impl}`requirements.authoring.history.storage`
// {impl}`requirements.authoring.history.storage.separation`
// {impl}`requirements.authoring.history.storage.access`
// {impl}`requirements.authoring.history.capture_scope`
// {impl}`requirements.authoring.history.capture_mode`
impl History {
    // {impl}`requirements.authoring.history.capture_failure`
    // {impl}`requirements.authoring.history.storage.retention`
    // {impl}`requirements.authoring.history.storage.export`
    // {impl}`requirements.authoring.history.output_ids`
    pub fn start(
        root: &Path,
        selection: &str,
        options: AuthoringOptions,
        profile: Option<&str>,
        stdout: bool,
    ) -> io::Result<Self> {
        let full = config::capture_transcripts()?;
        let dir = usage_state_root(root)?.join("authoring/history");
        if config::state_in_project(&dir, root)? {
            return Err(io::Error::other(
                "authoring history must be outside the project",
            ));
        }
        let mut directory = DirBuilder::new();
        directory.recursive(true);
        let mut open = OpenOptions::new();
        open.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            directory.mode(0o700);
            open.mode(0o600);
        }
        directory
            .create(&dir)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dir.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(&dir)?.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other(format!(
                    "{}: history directory must be private to the user",
                    dir.display()
                )));
            }
        }
        #[cfg(windows)]
        restrict_history_directory(&dir)?;
        let id = uuid::Uuid::new_v4().to_string();
        let path = dir.join(format!("{id}.jsonl"));
        let file = open
            .open(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let observations = Arc::new(Mutex::new(prior_observations(&dir, root)?));
        let history = Self {
            path,
            id,
            full,
            observations,
            secrets: Default::default(),
            writer: Arc::new(Mutex::new(Writer {
                file,
                seq: 0,
                attempts: 0,
                failure: None,
                by_run: HashMap::new(),
            })),
        };
        let mut effective =
            json!({"force":options.force || stdout,"stdout":stdout,"verbose":options.verbose});
        if let Some(policy) = options.policy {
            effective["policy"] = json!(policy.name());
        }
        if let Some(profile) = profile {
            effective["config"] = json!(profile);
        }
        history.event("request_started",json!({"version":1,"request_id":history.id,"project_root":root,"selection":selection,"options":effective,"capture_mode":if full {"full"} else {"metadata_only"}}))?;
        eprintln!("Authoring request {}", history.id);
        Ok(history)
    }

    // {impl}`requirements.authoring.history.format`
    // {impl}`requirements.authoring.history.order`
    // {impl}`requirements.authoring.history.capture_failure`
    pub fn event(&self, event: &str, mut fields: Value) -> io::Result<u64> {
        let mut w = self.writer.lock().unwrap();
        if let Some(error) = &w.failure {
            return Err(io::Error::other(error.clone()));
        }
        let seq = w.seq + 1;
        fields["seq"] = json!(seq);
        fields["event"] = json!(event);
        if event == "request_finished" {
            fields["provider_attempt_count"] = json!(w.attempts);
        }
        let mut line = serde_json::to_vec(&fields)?;
        line.push(b'\n');
        if let Err(e) = w.file.write_all(&line) {
            let msg = format!("{}: {e}", self.path.display());
            w.failure = Some(msg.clone());
            return Err(io::Error::new(e.kind(), msg));
        }
        w.seq = seq;
        if event == "attempt_started" {
            w.attempts += 1;
        }
        Ok(seq)
    }

    // {impl}`requirements.authoring.history.incomplete`
    pub fn finish<T>(
        &self,
        result: io::Result<T>,
        status: impl FnOnce(&T) -> &'static str,
    ) -> io::Result<T> {
        let outcome = match &result {
            Ok(value) => status(value),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => "cancelled",
            Err(_) => "failed",
        };
        self.event("request_finished", json!({"outcome":outcome}))?;
        result
    }
    // {impl}`requirements.authoring.history.execution.barriers`
    pub fn round(&self, previous: Option<u64>) -> io::Result<u64> {
        self.event("round_started", json!({"after_round_seq":previous}))
    }
    // {impl}`requirements.authoring.history.execution`
    // {impl}`requirements.authoring.history.identity`
    pub fn queue(&self, selection: u64) -> io::Result<AssessmentHistory> {
        let seq = self.event(
            "assessment_queued",
            json!({"selection_seq":selection,"time_ms":now()}),
        )?;
        Ok(AssessmentHistory {
            history: self.clone(),
            seq,
            latest: Arc::new(std::sync::atomic::AtomicU64::new(seq)),
        })
    }
}

#[derive(Clone)]
pub(super) struct AssessmentHistory {
    pub history: History,
    pub seq: u64,
    pub latest: Arc<std::sync::atomic::AtomicU64>,
}
impl AssessmentHistory {
    pub fn started(&self) -> io::Result<()> {
        self.history
            .event(
                "assessment_started",
                json!({"assessment_seq":self.seq,"time_ms":now()}),
            )
            .map(drop)
    }
    // {impl}`requirements.authoring.history.outcome`
    pub fn finished(&self, outcome: &str, determination: Option<&str>) -> io::Result<()> {
        let mut fields = json!({"assessment_seq":self.seq,"time_ms":now(),"outcome":outcome});
        if let Some(kind) = determination {
            fields["determination"] = json!(kind);
        }
        self.history.event("assessment_finished", fields).map(drop)
    }
    // {impl}`requirements.authoring.history.transcript.evidence`
    // {impl}`requirements.authoring.history.offline`
    pub fn evidence(&self, value: &Value) -> io::Result<()> {
        if self.history.full {
            self.history.content(
                "evidence_produced",
                json!({"assessment_seq":self.seq,"evidence":value}),
            )?;
        }
        Ok(())
    }
    pub fn attempt(&self, run: &str, fields: Value) -> io::Result<u64> {
        let seq = self.history.event("attempt_started", fields)?;
        self.history
            .writer
            .lock()
            .unwrap()
            .by_run
            .entry(run.into())
            .or_default()
            .push(seq);
        Ok(seq)
    }
    // {impl}`requirements.authoring.history.execution.usage`
    pub fn usage(
        &self,
        run: &str,
        usage: &trust_but_verify::graph::UsageStats,
        children: &[PathBuf],
    ) -> io::Result<()> {
        let attempts = {
            let mut writer = self.history.writer.lock().unwrap();
            let mut attempts = writer.by_run.get(run).cloned().unwrap_or_default();
            for child in children
                .iter()
                .filter_map(|path| path.file_stem()?.to_str())
            {
                if let Some(child_attempts) = writer.by_run.get(child) {
                    attempts.extend_from_slice(child_attempts);
                }
            }
            attempts.sort_unstable();
            attempts.dedup();
            if !children.is_empty() {
                writer.by_run.insert(run.into(), attempts.clone());
            }
            attempts
        };
        self.history.event("usage_recorded",json!({"run_id":run,"assessment_seq":self.seq,"attempt_seqs":attempts,"provider_usage":usage})).map(drop)
    }
}

use crate::index::{EvidenceState, LoadedDetailEvidence};
use std::io::{BufRead, BufReader};

struct Observation {
    time: u128,
    request_id: String,
    seq: u64,
    validity: String,
}
type Observations = HashMap<(String, String, String), Observation>;

fn prior_observations(dir: &Path, root: &Path) -> io::Result<Observations> {
    let mut rows = Observations::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path().extension().and_then(|x| x.to_str()) != Some("jsonl")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let mut reader = BufReader::new(File::open(entry.path())?);
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
            continue;
        };
        let Ok(header) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if header["project_root"] != json!(root) {
            continue;
        }
        let Some(id) = header["request_id"].as_str() else {
            continue;
        };
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
                break;
            }
            let Ok(text) = std::str::from_utf8(&line) else {
                break;
            };
            // Skip large content-bearing lines without deserializing their payloads.
            if !text.contains("\"event\":\"selection_decided\"") {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                break;
            };
            if v["event"] != "selection_decided" {
                continue;
            }
            if let (
                Some(subject),
                Some(kind),
                Some(evidence),
                Some(time),
                Some(seq),
                Some(validity),
            ) = (
                v["subject"].as_str(),
                v["criterion_class"].as_str(),
                v["evidence_id"].as_str(),
                v["observation_ns"].as_u64(),
                v["seq"].as_u64(),
                v["validity"].as_str(),
            ) {
                let key = (subject.into(), kind.into(), evidence.into());
                if rows.get(&key).is_none_or(|prior| prior.time < time as u128) {
                    rows.insert(
                        key,
                        Observation {
                            time: time.into(),
                            request_id: id.into(),
                            seq,
                            validity: validity.into(),
                        },
                    );
                }
            }
        }
    }
    Ok(rows)
}

impl History {
    // {impl}`requirements.authoring.history.selection`
    // {impl}`requirements.authoring.history.selection.causes`
    // {impl}`requirements.authoring.history.selection.transitions`
    pub fn select(
        &self,
        round: u64,
        phase: &str,
        subject: &AuthoringSubject,
        evidence: Option<&LoadedDetailEvidence>,
        kind: &str,
        decision: &str,
        force: bool,
        extra: &[Value],
        edits: &[u64],
    ) -> io::Result<u64> {
        let raw = evidence.and_then(LoadedDetailEvidence::raw);
        let saved = raw.and_then(|v| serde_json::from_str::<Value>(v).ok());
        let prior = saved
            .as_ref()
            .and_then(|v| Judgment::from_value(&v["determination"]).ok());
        let validity = match evidence.map(LoadedDetailEvidence::state) {
            Some(
                EvidenceState::Valid | EvidenceState::Fixme | EvidenceState::DeterminationFalse,
            ) => "current",
            Some(EvidenceState::Missing) => "missing",
            Some(EvidenceState::Invalid) if prior.is_some() => "stale",
            Some(EvidenceState::Invalid | EvidenceState::Unreadable) => "invalid",
            _ => "unknown",
        };
        let label = subject.label();
        let digest = raw.map(|s| fingerprint(s.as_bytes()));
        let mut causes = extra.to_vec();
        if force {
            causes.push(json!({"kind":"force"}));
        }
        if validity == "missing" {
            causes.push(json!({"kind":"missing"}));
        }
        for edit in edits {
            causes.push(json!({"kind":"automatic_correction","edit_seq":edit}));
        }
        if matches!(validity, "invalid" | "stale") && extra.is_empty() {
            causes.push(json!({"kind":"other","code":validity}));
        }
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let mut fields = json!({"subject":label,"round_seq":round,"phase":phase,"evidence_id":digest,"prior_determination":prior.as_ref().map(Judgment::kind),"validity":validity,"criterion_class":kind,"decision":decision,"causes":causes,"observation_ns":time});
        let key = digest.map(|hash| (label, kind.to_owned(), hash));
        let mut previous = self.observations.lock().unwrap();
        if let Some(key) = &key
            && prior == Some(Judgment::True)
            && validity == "stale"
        {
            let last = previous.get(key);
            fields["transition"] = json!(match last.map(|o| o.validity.as_str()) {
                Some("current") => "became_stale",
                Some("stale") => "still_stale",
                _ => "unknown",
            });
            fields["previous_observation"] =
                json!(last.map(|o| json!({"request_id":o.request_id,"seq":o.seq})));
        }
        let seq = self.event("selection_decided", fields)?;
        if let Some(key) = key {
            previous.insert(
                key,
                Observation {
                    time: time.into(),
                    request_id: self.id.clone(),
                    seq,
                    validity: validity.into(),
                },
            );
        }
        Ok(seq)
    }
}

/// Drop transport-only and opaque model fields before a transcript value reaches disk.
/// Never format the original value in a diagnostic or omission marker.
// {impl}`requirements.authoring.history.transcript.reasoning`
// {impl}`requirements.authoring.history.transcript.omissions`
// {impl}`requirements.authoring.history.transcript.redaction`
fn sanitize(value: &mut Value, location: &str, secrets: &[String], omissions: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if matches!(
                map.get("type").and_then(Value::as_str),
                Some("reasoning" | "opaque" | "thinking" | "redacted_thinking")
            ) {
                *value = Value::Null;
                omissions.push(json!({"field":location,"reason":"redacted"}));
                return;
            }
            let keys: Vec<_> = map.keys().cloned().collect();
            for key in keys {
                let segment = key.replace('~', "~0").replace('/', "~1");
                let path = format!("{location}/{segment}");
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "raw"
                        | "native"
                        | "reasoningcontent"
                        | "reasoning_content"
                        | "thinking"
                        | "headers"
                        | "authorization"
                        | "proxy-authorization"
                        | "api_key"
                        | "api-key"
                        | "x-api-key"
                        | "credentials"
                        | "access_key_id"
                        | "secret_access_key"
                        | "session_token"
                ) || (key == "reasoning"
                    && !map[&key].as_object().is_some_and(|options| {
                        options.iter().all(|(name, value)| {
                            matches!(name.as_str(), "effort" | "summary")
                                && (value.is_string() || value.is_null())
                        })
                    }))
                {
                    map.remove(&key);
                    omissions.push(json!({"field":path,"reason":"redacted"}));
                } else {
                    sanitize(map.get_mut(&key).unwrap(), &path, secrets, omissions);
                }
            }
        }
        Value::Array(values) => {
            for (i, item) in values.iter_mut().enumerate() {
                sanitize(item, &format!("{location}/{i}"), secrets, omissions);
            }
        }
        Value::String(text) => {
            let mut clean = crate::redaction::redact_text(text).into_owned();
            for secret in secrets {
                if !secret.is_empty() {
                    clean = clean.replace(secret, "<redacted>");
                }
            }
            if clean != *text || clean.contains("[REDACTED:") {
                *text = clean;
                omissions.push(json!({"field":location,"reason":"redacted"}));
            }
        }
        _ => {}
    }
}
impl History {
    // {impl}`requirements.authoring.history.transcript.credentials`
    pub fn protect_credentials(&self, backend: &config::BackendConfig) {
        use config::BackendConfig::*;
        if !self.full {
            return;
        }
        let mut secrets = self.secrets.lock().unwrap();
        match backend {
            Openai(c) => secrets.extend(c.api_key().ok()),
            Ollama(c) => secrets.extend(c.api_key().ok().flatten()),
            Bedrock(c) => {
                if let Some(creds) = &c.credentials {
                    secrets.extend([
                        creds.access_key_id.expose_secret().to_owned(),
                        creds.secret_access_key.expose_secret().to_owned(),
                    ]);
                    secrets.extend(
                        creds
                            .session_token
                            .as_ref()
                            .map(|s| s.expose_secret().to_owned()),
                    );
                }
                for name in [
                    "AWS_ACCESS_KEY_ID",
                    "AWS_SECRET_ACCESS_KEY",
                    "AWS_SESSION_TOKEN",
                ] {
                    secrets.extend(std::env::var(name).ok());
                }
            }
        }
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
    }
    // {impl}`requirements.authoring.history.omit_payloads`
    // {impl}`requirements.authoring.history.metadata_only`
    pub fn content(&self, event: &str, mut fields: Value) -> io::Result<u64> {
        if !self.full {
            return Ok(0);
        }
        let mut omissions = fields
            .as_object_mut()
            .and_then(|object| object.remove("omissions"))
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        sanitize(
            &mut fields,
            "",
            &self.secrets.lock().unwrap(),
            &mut omissions,
        );
        if !omissions.is_empty() {
            fields["omissions"] = json!(omissions);
        }
        self.event(event, fields)
    }
}
/// Hold a prepared tool or opening value until the transport receives its message.
/// If the check ends first, the read is still recorded with no delivered value.
struct PreparedObservations {
    history: History,
    rows: Mutex<Vec<Value>>,
}
impl PreparedObservations {
    fn flush(&self, delivered: bool) -> io::Result<()> {
        for mut fields in self.rows.lock().unwrap().drain(..) {
            if !delivered {
                fields["delivered_value"] = Value::Null;
            }
            self.history.content("input_observed", fields)?;
        }
        Ok(())
    }
}
impl Drop for PreparedObservations {
    fn drop(&mut self) {
        // The writer retains an I/O error for the caller finishing this request.
        let _ = self.flush(false);
    }
}
impl AssessmentHistory {
    // {impl}`requirements.authoring.history.transcript.submissions`
    pub fn observe_check(&self, check: u64, run: String, reason: String) -> Sink {
        let trace = self.clone();
        let pending = PreparedObservations {
            history: self.history.clone(),
            rows: Default::default(),
        };
        let last = std::sync::atomic::AtomicU64::new(0);
        Arc::new(move |event, mut fields| {
            use std::sync::atomic::Ordering;
            fields["check_seq"] = json!(check);
            let seq = match event {
                "attempt_started" => {
                    if fields["cause_seq"] == 0 {
                        fields["cause_seq"] = json!(check);
                        fields["reason"] = json!(reason);
                    }
                    fields["run_id"] = json!(run);
                    let seq = trace.attempt(&run, fields)?;
                    last.store(seq, Ordering::Relaxed);
                    Ok(seq)
                }
                "input_observed" if !fields["delivered_value"].is_null() => {
                    pending.rows.lock().unwrap().push(fields);
                    return Ok(0);
                }
                "provider_request" => {
                    pending.flush(true)?;
                    fields["attempt_seq"] = json!(last.load(Ordering::Relaxed));
                    trace.history.content(event, fields)
                }
                "submission_decided" => {
                    if let Some(accepted) = fields.get("accepted") {
                        if let Ok(result) = serde_json::from_value::<
                            super::corrections::AssessmentResult,
                        >(accepted.clone())
                            && let Ok((determination, rationale)) = result.evidence()
                        {
                            fields["determination"] = json!(determination.kind());
                            fields["rationale"] = json!(rationale);
                        } else if let Some(determination) = accepted.get("determination") {
                            let decision = determination.clone();
                            let rationale = accepted["rationale"].clone();
                            fields["determination"] = decision;
                            fields["rationale"] = rationale;
                        }
                    }
                    if let Some(corrections) = fields
                        .pointer("/accepted/corrections")
                        .and_then(Value::as_array)
                    {
                        fields["findings"] = json!(
                            corrections
                                .iter()
                                .map(|c| json!({"finding_id":finding_id(&run,c),"correction":c}))
                                .collect::<Vec<_>>()
                        );
                    }
                    trace.history.content(event, fields)
                }
                _ => trace.history.content(event, fields),
            }?;
            if seq != 0
                && matches!(
                    event,
                    "attempt_started"
                        | "provider_response"
                        | "provider_error"
                        | "submission_decided"
                )
            {
                trace.latest.store(seq, Ordering::Relaxed);
            }
            Ok(seq)
        })
    }
}

pub(super) type Sink = Arc<dyn Fn(&'static str, Value) -> io::Result<u64> + Send + Sync>;

/// Scope the private recorder to the check's future, including across thread hops.
pub(super) async fn observe<T>(
    full: bool,
    sink: Sink,
    work: impl std::future::Future<Output = T>,
) -> T {
    use tracing::{Instrument, instrument::WithSubscriber};
    use tracing_subscriber::{Registry, registry::LookupSpan};
    let dispatch = tracing::Dispatch::new(Registry::default());
    let span = tracing::dispatcher::with_default(
        &dispatch,
        || tracing::info_span!(target: "habeas::authoring::history", "authoring_check"),
    );
    let registry = dispatch
        .downcast_ref::<Registry>()
        .expect("local history registry");
    registry
        .span(&span.id().expect("enabled check span"))
        .expect("registered span")
        .extensions_mut()
        .insert((full, sink));
    work.instrument(span).with_subscriber(dispatch).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writer(path: &Path, file: File) -> History {
        History {
            writer: Arc::new(Mutex::new(Writer {
                file,
                seq: 0,
                attempts: 0,
                failure: None,
                by_run: HashMap::new(),
            })),
            observations: Default::default(),
            secrets: Default::default(),
            path: path.into(),
            id: "request".into(),
            full: true,
        }
    }

    // {test}`requirements.authoring.history.transcript.omissions`
    // {test}`requirements.authoring.history.transcript.reasoning`
    // {test}`requirements.authoring.history.transcript.credentials`
    // {test}`requirements.authoring.history.transcript.observations`
    #[test]
    fn persisted_observations_distinguish_unsent_values_and_exclude_all_configured_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("request.jsonl");
        let history = writer(&path, File::create(&path).unwrap());
        for backend in [
            json!({"backend":"openai","model":"fixture","api_key":"openai-sentinel"}),
            json!({"backend":"ollama","model":"fixture","api_key":"ollama-sentinel"}),
            json!({"backend":"bedrock","model":"fixture","credentials":{"access_key_id":"access-sentinel","secret_access_key":"secret-sentinel","session_token":"session-sentinel"}}),
        ] {
            history.protect_credentials(&serde_json::from_value(backend).unwrap());
        }
        history.content("provider_response",json!({"payload":{"message":"echo openai-sentinel ollama-sentinel access-sentinel secret-sentinel session-sentinel","items":[{"type":"reasoning","text":"hidden-sentinel"}],"authorization":"header-sentinel"},"omissions":[{"field":"/source","reason":"denied"}]})).unwrap();
        history
            .content("provider_request", json!({"payload":{"model":"visible"}}))
            .unwrap();
        let trace = history.queue(1).unwrap();
        let sink = trace.observe_check(3, "fixture".into(), "initial".into());
        sink("input_observed",json!({"dependency":"read","resolved_value":"prepared body","delivered_value":"prepared body"})).unwrap();
        drop(sink);
        let bytes = fs::read_to_string(path).unwrap();
        assert!(!bytes.contains("sentinel"));
        let rows: Vec<Value> = bytes
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        for field in [
            "/payload/message",
            "/payload/items/0",
            "/payload/authorization",
        ] {
            assert!(
                rows[0]["omissions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"field":field,"reason":"redacted"}))
            );
        }
        assert!(
            rows[0]["omissions"]
                .as_array()
                .unwrap()
                .contains(&json!({"field":"/source","reason":"denied"}))
        );
        assert!(rows[1].get("omissions").is_none());
        let unsent = rows.last().unwrap();
        assert_eq!(unsent["event"], "input_observed");
        assert_eq!(unsent["check_seq"], 3);
        assert_eq!(unsent["resolved_value"], "prepared body");
        assert_eq!(unsent["delivered_value"], Value::Null);
    }

    // {test}`requirements.authoring.history.capture_failure`
    #[test]
    fn an_append_error_preserves_the_incomplete_file_and_reports_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("request.jsonl");
        let prefix = b"{\"event\":\"request_started\",\"seq\":1}\n";
        fs::write(&path, prefix).unwrap();
        let history = writer(&path, File::open(&path).unwrap());
        let failure = history.round(None).unwrap_err().to_string();
        assert!(
            failure.contains(path.to_str().unwrap()) && failure.contains("os error"),
            "{failure}"
        );
        assert_eq!(
            history
                .finish(Ok(()), |_| "completed")
                .unwrap_err()
                .to_string(),
            failure
        );
        assert_eq!(fs::read(path).unwrap(), prefix);
    }

    // {test}`requirements.authoring.history.incomplete`
    #[test]
    fn a_partial_utf8_tail_does_not_hide_the_last_complete_observation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let path = dir.path().join("request.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            json!({"project_root":root,"request_id":"request","event":"request_started"})
        )
        .unwrap();
        writeln!(file,"{}",json!({"event":"selection_decided","seq":2,"subject":"req","criterion_class":"requirement","evidence_id":"id","observation_ns":10,"validity":"current"})).unwrap();
        file.write_all(b"{\"event\":\"request_finished\",\"text\":\"\xc3")
            .unwrap();
        let prior = prior_observations(dir.path(), &root).unwrap();
        assert_eq!(prior.values().next().unwrap().seq, 2);
    }

    // {test}`requirements.authoring.history.transcript.reasoning`
    // {test}`requirements.authoring.history.transcript.credentials`
    // {test}`requirements.authoring.history.transcript.omissions`
    #[test]
    fn omissions_identify_each_hidden_field_without_copying_its_value() {
        let mut value = json!({"reply":[{"type":"thinking","text":"private thoughts"},{"type":"text","text":"visible"}],"a/b~c":{"headers":{"Authorization":"Bearer example"},"reasoning_content":"private thoughts","reasoning":{"text":"private thoughts"}},"error":"echoed sample-key"});
        let mut omissions = vec![];
        sanitize(&mut value, "", &["sample-key".into()], &mut omissions);
        assert_eq!(
            value,
            json!({"reply":[null,{"type":"text","text":"visible"}],"a/b~c":{},"error":"echoed <redacted>"})
        );
        for field in [
            "/reply/0",
            "/a~1b~0c/headers",
            "/a~1b~0c/reasoning_content",
            "/a~1b~0c/reasoning",
            "/error",
        ] {
            assert!(omissions.contains(&json!({"field":field,"reason":"redacted"})));
        }
        assert_eq!(omissions.len(), 5);
    }
}
