mod common;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

// {cite}`habeas:util`
#[derive(Default)]
struct Requests {
    subjects: Vec<String>,
    conversations: Vec<(String, Value)>,
    structural_requests: Vec<Value>,
    active: usize,
    peak: usize,
    first_pair_overlapped: bool,
    shared_file_reassessments: usize,
    reassessment_peer_arrived: bool,
    observed_source: Option<PathBuf>,
    source_snapshots: Vec<(String, String)>,
    /// Each request's subject with when it arrived and when it was answered.
    timeline: Vec<(String, Instant, Option<Instant>)>,
}

// {cite}`habeas:util`
#[derive(Clone, Copy)]
enum Behavior {
    Judgments {
        failing_subject: Option<&'static str>,
    },
    DeniedRead {
        subject: &'static str,
        hold_other_requests: bool,
    },
    #[cfg_attr(not(unix), allow(dead_code))]
    MixedJudgments,
    #[cfg_attr(not(unix), allow(dead_code))]
    WaitAfterFirst,
    PauseAfterSuccess,
    /// The subject's first request is throttled with HTTP 429.
    ThrottledOnce {
        subject: &'static str,
    },
    /// A judgment is false when the prompt shows a closed issue.
    ClosedIssueIsFalse,
    /// Hold the three post-warmup requirement requests until all arrive.
    WarmupBarrier,
    ReadEachSubject,
    ReadSharedHelper,
    RepairReferences {
        file: &'static str,
        selector: &'static str,
    },
    RepairSharedReferences,
    PausedPeer {
        unreachable: bool,
    },
}

// {cite}`habeas:util`
struct Server {
    endpoint: String,
    requests: Arc<(Mutex<Requests>, Condvar)>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    // {cite}`habeas:util`
    fn start(require_overlap: bool, failing_subject: Option<&'static str>) -> Self {
        Self::start_with(require_overlap, Behavior::Judgments { failing_subject })
    }

    // {cite}`habeas:util`
    fn start_with(require_overlap: bool, behavior: Behavior) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new((Mutex::new(Requests::default()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_requests = requests.clone();
        let worker_stop = stop.clone();
        let thread = thread::spawn(move || {
            let mut workers = Vec::new();
            while !worker_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = worker_requests.clone();
                        let stop = worker_stop.clone();
                        workers.push(thread::spawn(move || {
                            serve(stream, requests, require_overlap, behavior, stop);
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("cannot accept mock request: {error}"),
                }
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });
        Self {
            endpoint,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    // {cite}`habeas:util`
    fn subjects(&self) -> Vec<String> {
        self.requests.0.lock().unwrap().subjects.clone()
    }

    /// Each request's subject, arrival, and answer, in arrival order.
    // {cite}`habeas:util`
    fn timeline(&self) -> Vec<(String, Instant, Option<Instant>)> {
        self.requests.0.lock().unwrap().timeline.clone()
    }
}

impl Drop for Server {
    // {test}`requirements.authoring.concurrency`
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

// {cite}`habeas:util`
fn serve(
    mut stream: TcpStream,
    requests: Arc<(Mutex<Requests>, Condvar)>,
    require_overlap: bool,
    behavior: Behavior,
    stop: Arc<AtomicBool>,
) {
    // Accepted sockets can inherit the listener's nonblocking mode (macOS).
    // This worker uses blocking reads; the timeout must govern incomplete requests.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut length = None;
    loop {
        let mut line = String::new();
        // A client cancelled by an interruption may close a connection it
        // opened before sending a request; that connection is abandoned.
        if !matches!(reader.read_line(&mut line), Ok(read) if read > 0) {
            return;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut bytes = vec![0; length.expect("request content length")];
    reader.read_exact(&mut bytes).unwrap();
    let request: Value = serde_json::from_slice(&bytes).unwrap();
    // The subject message follows the system prompt.
    let prompt = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["content"].as_str())
        .unwrap();
    // These batch scenarios script one behavioral outcome per ordinary requirement.
    let system = request["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    if system.starts_with("Does each tracking issue")
        || prompt.contains("# Review roots")
        || request["messages"][0]["content"]
            .as_str()
            .is_some_and(|s| s.starts_with("Reassess structural properties"))
    {
        let result = if system.starts_with("Does each tracking issue") {
            json!([{"issue":"example/queue#125","related":true,"rationale":"Tracks the zero-capacity gap."}])
        } else {
            requests
                .0
                .lock()
                .unwrap()
                .structural_requests
                .push(request.clone());
            json!({"status":"success","rationale":"Structural review complete."})
        };
        let body = json!({"model":"fixture-model","created_at":"2026-01-01T00:00:00Z","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"submit_result","arguments":{"result":result}}}]},"done":true,"done_reason":"stop","prompt_eval_count":0,"eval_count":0}).to_string();
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        return;
    }
    let subject = prompt
        .lines()
        .find_map(|line| {
            line.strip_prefix("Subject: ")
                .or_else(|| {
                    // A citation review names its item before its citations.
                    line.strip_prefix("Item under review: ")
                        .map(|rest| rest.split(" Citations to check:").next().unwrap())
                })
                .or_else(|| {
                    // A site review names its site before its requirement.
                    line.strip_prefix("Site under review: ")
                        .map(|rest| rest.split(" Requirement:").next().unwrap())
                })
        })
        .expect("assessment subject")
        .to_owned();

    let (lock, arrived) = &*requests;
    let mut state = lock.lock().unwrap();
    if let Some(path) = &state.observed_source {
        let source = fs::read_to_string(path).unwrap();
        state.source_snapshots.push((subject.clone(), source));
    }
    let previous = state.subjects.iter().filter(|s| *s == &subject).count();
    let first_for_subject = previous == 0;
    state.subjects.push(subject.clone());
    state.conversations.push((subject.clone(), request.clone()));
    let position = state.timeline.len();
    state.timeline.push((subject.clone(), Instant::now(), None));
    let first_request = state.subjects.len() == 1;
    state.active += 1;
    state.peak = state.peak.max(state.active);
    // In this fixture each subject calls twice before the edit and once after.
    let reassessing = matches!(behavior, Behavior::RepairSharedReferences) && previous == 2;
    if reassessing {
        state.shared_file_reassessments += 1;
    }
    arrived.notify_all();
    if reassessing && state.shared_file_reassessments == 2 {
        // Let the first reassessment warm the cache. Hold the next reply
        // until a peer arrives, so overlap does not depend on machine speed.
        let (next, _) = arrived
            .wait_timeout_while(state, Duration::from_secs(10), |s| {
                s.shared_file_reassessments < 3
            })
            .unwrap();
        state = next;
        state.reassessment_peer_arrived = state.shared_file_reassessments >= 3;
    }
    if require_overlap && state.subjects.len() == 1 {
        let (next, _) = arrived
            .wait_timeout_while(state, Duration::from_secs(3), |state| {
                state.subjects.len() < 2
            })
            .unwrap();
        state = next;
        state.first_pair_overlapped = state.subjects.len() >= 2;
    }
    if matches!(behavior, Behavior::WarmupBarrier)
        && subject.starts_with("requirement ")
        && state
            .subjects
            .iter()
            .filter(|s| s.starts_with("requirement "))
            .count()
            > 1
    {
        let (next, timeout) = arrived
            .wait_timeout_while(state, Duration::from_secs(10), |state| {
                state
                    .subjects
                    .iter()
                    .filter(|s| s.starts_with("requirement "))
                    .count()
                    < 4
            })
            .unwrap();
        state = next;
        assert!(
            !timeout.timed_out(),
            "post-warmup requests did not run concurrently"
        );
    }
    drop(state);
    // The denied subject's first request reads a denied file; once the
    // denial comes back as a tool error, it submits like the others.
    let denied = first_for_subject
        && matches!(behavior, Behavior::DeniedRead { subject: denied, .. } if subject == denied);
    let wait_for_interrupt = matches!(
        behavior,
        Behavior::WaitAfterFirst | Behavior::PauseAfterSuccess
    ) && !first_request;
    let held = wait_for_interrupt
        || (!denied
            && matches!(
                behavior,
                Behavior::DeniedRead {
                    hold_other_requests: true,
                    ..
                }
            ));
    if wait_for_interrupt {
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(10));
        }
    } else if held {
        // Keep the second assessment in flight until the denied assessment has
        // failed and a queued assessment takes its slot.
        let mut state = lock.lock().unwrap();
        while state.subjects.len() < 3 && !stop.load(Ordering::Relaxed) {
            let (next, _) = arrived
                .wait_timeout(state, Duration::from_millis(50))
                .unwrap();
            state = next;
        }
    }
    let failed = matches!(behavior, Behavior::Judgments { failing_subject: Some(name) } if subject == name)
        || (matches!(behavior, Behavior::MixedJudgments)
            && subject == "example requirements.alpha_case");
    let determination = match (behavior, subject.as_str()) {
        (Behavior::MixedJudgments, "requirement requirements.alpha") => json!(false),
        (Behavior::WaitAfterFirst, _) => json!(false),
        (Behavior::MixedJudgments, "requirement requirements.beta") => json!({"FIXME": ["#123"]}),
        (Behavior::ClosedIssueIsFalse, _) if prompt.contains("\"state\": \"closed\"") => {
            json!(false)
        }
        (Behavior::ClosedIssueIsFalse, _)
            if system.contains("Revisit the recorded acknowledged gaps") =>
        {
            json!({"FIXME":["example/queue#125"]})
        }
        _ => json!(true),
    };
    let rationale = if matches!(behavior, Behavior::MixedJudgments)
        && subject == "requirement requirements.alpha"
    {
        "Fixture false rationale:\n\n- The implementation omits a boundary case.\n- Add an assertion for that case.".to_owned()
    } else {
        format!(
            "Fixture judgment for {subject}; src/lib.rs supplies the implementation and test inputs."
        )
    };
    let throttled = first_for_subject
        && matches!(behavior, Behavior::ThrottledOnce { subject: name } if subject == name);
    let response = if throttled {
        json!({"error": "fixture provider is throttling"})
    } else if failed {
        json!({"error": "fixture model rejected this subject"})
    } else if (matches!(
        behavior,
        Behavior::RepairSharedReferences | Behavior::PausedPeer { .. }
    ) || (matches!(behavior, Behavior::RepairReferences { .. })
        && subject.ends_with("alpha")))
        && previous < 2
    {
        let (file, selector) = match behavior {
            Behavior::RepairReferences { file, selector } => (file, selector),
            _ => ("src/lib.rs", "fn[shared]"),
        };
        let (name, arguments) = if previous == 0 {
            ("read_node", json!({"path":file,"location":selector}))
        } else {
            let correction = match behavior {
                Behavior::PausedPeer { unreachable: true } if subject.ends_with("alpha") => {
                    json!({"kind":"add_reference","role":"test","file":"src/lib.rs","selector":"fn[removed]","rationale":"Check the removed boundary."})
                }
                Behavior::PausedPeer { unreachable: false } if subject.ends_with("alpha") => {
                    json!({"kind":"manual","instruction":"Assert the missing boundary.","rationale":"The boundary goes unchecked."})
                }
                _ => {
                    json!({"kind":"add_reference","file":file,"selector":selector,"role":"test","rationale":"Shared exercises this requirement."})
                }
            };
            (
                "submit_result",
                json!({"result":{"status":"failed","corrections":[correction]}}),
            )
        };
        json!({"model":"fixture-model","created_at":"2026-01-01T00:00:00Z","message":{"role":"assistant","content":"","tool_calls":[{"id":"fixture","type":"function","function":{"name":name,"arguments":arguments}}]},"done":true,"done_reason":"stop","prompt_eval_count":11,"eval_count":7})
    } else if first_for_subject
        && matches!(
            behavior,
            Behavior::ReadEachSubject | Behavior::ReadSharedHelper
        )
    {
        let name = if matches!(behavior, Behavior::ReadSharedHelper) {
            "shared"
        } else {
            subject.rsplit('.').next().unwrap()
        };
        json!({
            "model":"fixture-model", "created_at":"2026-01-01T00:00:00Z",
            "message":{"role":"assistant", "content":"", "tool_calls":[{
                "id":format!("read-{name}"), "type":"function", "function":{
                    "name":"read_node", "arguments":{"path":"src/lib.rs", "location":format!("fn[{name}]")}
                }
            }]},
            "done":true, "done_reason":"stop", "prompt_eval_count":11, "eval_count":7
        })
    } else if denied {
        json!({
            "model":"fixture-model", "created_at":"2026-01-01T00:00:00Z",
            "message":{"role":"assistant", "content":"", "tool_calls":[{
                "id":"denied-read", "type":"function", "function":{
                    "name":"read_node", "arguments":{"path":"evidence/private.txt"}
                }
            }]},
            "done":true, "done_reason":"stop", "prompt_eval_count":11, "eval_count":7
        })
    } else {
        let mut arguments = json!({"determination": determination, "rationale": rationale});
        if prompt.contains("Site under review: ") {
            arguments["applies"] = json!(true);
        }
        if subject.starts_with("requirement ") || subject.starts_with("example ") {
            arguments = match determination {
                Value::Bool(true) => json!({"status":"success","rationale":rationale}),
                Value::Bool(false) if matches!(behavior, Behavior::WaitAfterFirst) => {
                    let name = subject.rsplit('.').next().unwrap();
                    json!({"status":"failed","corrections":[{"kind":"add_reference","role":"test","file":"src/lib.rs","selector":format!("fn[{name}]"),"rationale":rationale}]})
                }
                Value::Bool(false) => {
                    json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the missing check.","rationale":rationale}]})
                }
                other => {
                    json!({"status":"acknowledged_gap","entries":other["FIXME"],"rationale":rationale})
                }
            };
        }
        let submit = "submit_result";
        arguments = json!({"result":arguments});
        json!({
            "model":"fixture-model", "created_at":"2026-01-01T00:00:00Z",
            "message":{"role":"assistant", "content":"", "tool_calls":[{
                "id":"judgment", "type":"function", "function":{
                    "name":submit, "arguments":arguments
                }
            }]},
            "done":true, "done_reason":"stop", "prompt_eval_count":11, "eval_count":7
        })
    };
    let body = response.to_string();
    let (status, retry_after) = if throttled {
        ("429 Too Many Requests", "Retry-After: 0\r\n")
    } else if failed {
        ("400 Bad Request", "")
    } else {
        ("200 OK", "")
    };
    let mut state = lock.lock().unwrap();
    let sent = write!(
        stream,
        "HTTP/1.1 {status}\r\n{retry_after}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if !held {
        sent.unwrap();
    }
    state.timeline[position].2 = Some(Instant::now());
    state.active -= 1;
}

// {cite}`habeas:util`
struct Fixture {
    _temp: TempDir,
    project: PathBuf,
    config_root: PathBuf,
    state: PathBuf,
    config: PathBuf,
    config_text: String,
}

impl Fixture {
    // {cite}`habeas:util`
    fn new(endpoint: &str, concurrency: Option<usize>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let config_root = temp.path().join("config");
        let state = temp.path().join("state");
        for directory in [
            project.join("md"),
            project.join("src"),
            config_root.join("habeas"),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = 'batch-fixture'\nversion = '0.1.0'\nedition = '2024'\n",
        )
        .unwrap();
        fs::write(project.join("book.toml"), "[book]\nsrc = 'md'\n").unwrap();
        common::coverage_setup(&project);
        fs::write(
            project.join("md/SUMMARY.md"),
            "# Summary\n\n- [Requirements](requirements.md)\n",
        )
        .unwrap();
        fs::write(project.join("md/requirements.md"), ":::{req} alpha\nalpha MUST return one.\n:::\n\n:::{req} beta\nbeta MUST return two.\n:::\n\n:::{example} alpha_case\nCalling alpha returns one. {cite}`requirements.alpha`\n:::\n\n:::{req} delta\ndelta MUST return four.\n:::\n\n:::{req} gamma\ngamma MUST return three.\n:::\n\n:::{example} gamma_case\nCalling gamma returns three. {cite}`requirements.gamma`\n:::\n").unwrap();
        fs::write(project.join("src/lib.rs"), "// {impl}`requirements.alpha`\npub fn alpha() -> u8 { 1 }\n\n// {impl}`requirements.beta`\npub fn beta() -> u8 { 2 }\n\n// {test}`requirements.alpha_case`\n#[test]\nfn alpha_case() { assert_eq!(alpha(), 1); }\n\n// {impl}`requirements.gamma`\npub fn gamma() -> u8 { 3 }\n\n// {impl}`requirements.delta`\npub fn delta() -> u8 { 4 }\n\n// {test}`requirements.gamma_case`\n#[test]\nfn gamma_case() { assert_eq!(gamma(), 3); }\n").unwrap();
        let mut config_text = format!(
            "version = 1\n[authoring]\ndefault = 'mock'\n[authoring.configs.mock]\npolicy = 'once'\nbackend = 'ollama'\nmodel = 'fixture-model'\nendpoint = '{endpoint}'\n"
        );
        if let Some(concurrency) = concurrency {
            config_text.push_str(&format!("concurrency = {concurrency}\n"));
        }
        let config = config_root.join("habeas/config.toml");
        fs::write(&config, &config_text).unwrap();
        Self {
            _temp: temp,
            project,
            config_root,
            state,
            config,
            config_text,
        }
    }

    // {cite}`habeas:util`
    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    // {cite}`habeas:util`
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_habeas"));
        command
            .current_dir(&self.project)
            .env("XDG_CONFIG_HOME", &self.config_root)
            .env("APPDATA", &self.config_root)
            .env("XDG_STATE_HOME", &self.state)
            .env("LOCALAPPDATA", &self.state)
            // No test contacts GitHub: nothing listens on this port, so
            // issues are unreachable and count as open.
            .env("HABEAS_GITHUB_API_URL", "http://127.0.0.1:9");
        command
    }

    // {cite}`habeas:util`
    #[cfg(unix)]
    fn run_in_pty(&self, interrupt: bool, term: &str) -> Output {
        self.run_in_pty_with_args(interrupt, term, &["author", "--all"])
    }

    // {cite}`habeas:util`
    #[cfg(unix)]
    fn run_in_pty_with_args(&self, interrupt: bool, term: &str, args: &[&str]) -> Output {
        // Keep stdout piped: the bar belongs to stderr and must detect that
        // terminal independently. Python's stdlib provides a portable Unix PTY.
        let script = r#"
import errno
import fcntl
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 160, 0, 0))
process = subprocess.Popen(
    [sys.argv[1], *sys.argv[3:]],
    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=slave,
)
os.close(slave)
captured = bytearray()
interrupted = False
deadline = time.monotonic() + 20
try:
    while True:
        if time.monotonic() >= deadline:
            raise RuntimeError('habeas PTY test did not finish within 20 seconds')
        readable, _, _ = select.select([master], [], [], 0.1)
        if not readable:
            continue
        try:
            chunk = os.read(master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if not chunk:
            break
        captured.extend(chunk)
        plain = re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]', b'', captured)
        if sys.argv[2] == 'interrupt' and not interrupted and re.search(rb'Authoring[^\r\n]*\b[1-5]/6 finished\b', plain):
            process.send_signal(signal.SIGINT)
            interrupted = True
    stdout, _ = process.communicate(timeout=5)
finally:
    os.close(master)
    if process.poll() is None:
        process.kill()
        process.wait()
sys.stdout.buffer.write(stdout)
sys.stderr.buffer.write(captured)
if sys.argv[2] == 'interrupt' and not interrupted:
    raise RuntimeError('no partial progress frame was shown before completion')
raise SystemExit(process.returncode if process.returncode >= 0 else 128 - process.returncode)
"#;
        Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(env!("CARGO_BIN_EXE_habeas"))
            .arg(if interrupt { "interrupt" } else { "complete" })
            .args(args)
            .current_dir(&self.project)
            .env("XDG_CONFIG_HOME", &self.config_root)
            .env("APPDATA", &self.config_root)
            .env("XDG_STATE_HOME", &self.state)
            .env("LOCALAPPDATA", &self.state)
            .env("HABEAS_GITHUB_API_URL", "http://127.0.0.1:9")
            .env("TERM", term)
            .env("NO_COLOR", "1")
            .env("CLICOLOR_FORCE", "1")
            .output()
            .expect("PTY progress tests require python3 on Unix")
    }

    // {cite}`habeas:util`
    fn evidence(&self, name: &str) -> Value {
        common::subject_record(&self.project.join(format!("evidence/{name}.json")))
    }

    // {cite}`habeas:util`
    fn history_dir(&self) -> PathBuf {
        self.state.join(if cfg!(windows) {
            "habeas/state/authoring/history"
        } else {
            "habeas/authoring/history"
        })
    }

    fn history(&self) -> Vec<Vec<Value>> {
        fs::read_dir(self.history_dir())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = fs::read_to_string(&path).unwrap();
                assert!(
                    bytes.ends_with('\n'),
                    "unterminated record in {}",
                    path.display()
                );
                let rows: Vec<Value> = bytes
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert!(rows.iter().all(Value::is_object));
                assert_eq!(
                    path.file_stem().unwrap().to_str(),
                    rows[0]["request_id"].as_str()
                );
                rows
            })
            .collect()
    }
    fn usage(&self) -> Vec<Value> {
        let path = self.state.join(if cfg!(windows) {
            "habeas/state/authoring/usage"
        } else {
            "habeas/authoring/usage"
        });
        fs::read_dir(path)
            .unwrap()
            .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
            .collect()
    }
}

// {test}`requirements.authoring.assessment_kind.current_criterion`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.concurrency`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.ci.determination`
// {test}`requirements.authoring.progress`
// {test}`requirements.configuration.loading`
// {test}`requirements.authoring.configuration`
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.persistence`
#[test]
// {test}`requirements.authoring.prompt_parts`
fn batch_fills_evidence_preserves_current_records_and_reauthors_only_changed_inputs() {
    let server = Server::start(true, None);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        &source,
        format!(
            "{}\n// {{test}}`requirements.alpha`\n#[test]\nfn alpha_requirement() {{ assert_eq!(alpha(), 1); }}\n",
            fs::read_to_string(&source).unwrap().replace(
                "pub fn beta()",
                "// :::{fixme} requirements.beta\n// :github: example/app#123\n// Beta has no test yet.\n// :::\npub fn beta()",
            )
        ),
    )
    .unwrap();
    let output = fixture.run(&["author", "--all", "--config", "mock"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.subjects().len(), 6);
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(!fixture.project.join("evidence/rust").exists());
    let mut beta = fixture.evidence("requirements.beta");
    beta["determination"] = json!({"FIXME":["example/app#123"]});
    beta["criteria"]["behavioral"]["output"] = json!({"status":"acknowledged_gap", "entries":beta["determination"]["FIXME"], "rationale":"Acknowledged test gap."});
    beta["rationale"] = "The source explicitly acknowledges the missing beta test.".into();
    fs::write(
        fixture.project.join("evidence/requirements.beta.json"),
        serde_json::to_vec_pretty(&beta).unwrap(),
    )
    .unwrap();
    let example = fixture.evidence("requirements.alpha_case");
    let gamma = fixture.evidence("requirements.gamma");
    let gamma_case = fixture.evidence("requirements.gamma_case");
    for (record, name) in [(&example, "alpha_case"), (&gamma_case, "gamma_case")] {
        assert!(record.get("requirement").is_none(), "{record}");
        assert!(
            record["example"]
                .as_str()
                .unwrap()
                .contains(name.split('_').next().unwrap()),
            "{record}"
        );
    }
    let usage = fixture.usage();
    assert_eq!(usage.len(), 6);
    assert!(
        usage
            .iter()
            .all(|run| run["outcome"] == "completed" && run["evidence_written"] == true)
    );
    {
        let requests = server.requests.0.lock().unwrap();
        assert_eq!(
            requests.peak, 2,
            "the configured concurrency bounds in-flight requests"
        );
        assert!(
            requests.first_pair_overlapped,
            "a second assessment must start before the first model response"
        );
    }

    fs::write(&fixture.config, "invalid TOML [").unwrap();
    let no_op = fixture.run(&["author", "--all"]);
    assert!(
        no_op.status.success(),
        "{}",
        String::from_utf8_lossy(&no_op.stderr)
    );
    fs::remove_file(&fixture.config).unwrap();
    let no_config = fixture.run(&["author", "--all"]);
    assert!(
        no_config.status.success(),
        "{}",
        String::from_utf8_lossy(&no_config.stderr)
    );
    #[cfg(unix)]
    {
        let no_op_terminal = fixture.run_in_pty(false, "xterm-256color");
        assert!(
            no_op_terminal.status.success(),
            "{}",
            String::from_utf8_lossy(&no_op_terminal.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&no_op_terminal.stdout).trim(),
            "0 authored; 6 skipped as current; 0 failed"
        );
        assert!(!String::from_utf8_lossy(&no_op_terminal.stderr).contains("0/0 finished"));
    }
    assert_eq!(server.subjects().len(), 6);
    assert_eq!(fixture.usage().len(), 6);

    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let changed = fs::read_to_string(&source)
        .unwrap()
        .replace("-> u8 { 1 }", "-> u8 { 1_u8 }");
    fs::write(&source, changed).unwrap();
    let implementation_change = fixture.run(&["author", "--all"]);
    assert!(
        implementation_change.status.success(),
        "{implementation_change:?}"
    );
    let requests = server.requests.0.lock().unwrap();
    let structural = requests.structural_requests.last().unwrap();
    let system = structural["messages"][0]["content"].as_str().unwrap();
    let subject = structural["messages"][1]["content"].as_str().unwrap();
    assert!(system.contains("Reassess structural properties") && system.contains("submit_result"));
    assert!(
        !system.contains("Assess whether implementation roots")
            && !system.contains("requirements.alpha")
    );
    assert!(
        subject.contains("requirements.alpha") && subject.contains("Structural review complete.")
    );
    drop(requests);
    // Only the structural criterion used the edited implementation. The fixture
    // counts behavioral conversations and answers structural requests separately.
    assert_eq!(server.subjects().len(), 6);
    assert_eq!(
        fixture.evidence("requirements.alpha")["review_context"]["reused"],
        json!(["behavioral"])
    );
    fs::write(
        &source,
        fs::read_to_string(&source).unwrap().replace(
            "fn alpha_requirement() { assert_eq!(alpha(), 1); }",
            "fn alpha_requirement() { assert_eq!(alpha(), 1_u8); }",
        ),
    )
    .unwrap();
    #[cfg(unix)]
    let updated = fixture.run_in_pty(false, "xterm-256color");
    #[cfg(not(unix))]
    let updated = fixture.run(&["author", "--all"]);
    #[cfg(unix)]
    {
        let escape = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
        let raw = String::from_utf8_lossy(&updated.stderr);
        let plain = escape.replace_all(&raw, "");
        assert!(plain.contains("1/1 finished"), "{plain}");
        assert!(!plain.contains("6/6 finished"), "{plain}");
    }
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    assert_eq!(server.subjects().len(), 7);
    assert_eq!(
        server.subjects().last().unwrap(),
        "requirement requirements.alpha"
    );
    assert_eq!(fixture.usage().len(), 8);
    assert_eq!(
        String::from_utf8_lossy(&updated.stdout).trim(),
        "1 authored; 5 skipped as current; 0 failed; policy once"
    );
    assert_eq!(fixture.evidence("requirements.beta"), beta);
    assert_eq!(fixture.evidence("requirements.alpha_case"), example);
    assert_eq!(fixture.evidence("requirements.gamma"), gamma);
    assert_eq!(fixture.evidence("requirements.gamma_case"), gamma_case);
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

// {test}`requirements.authoring.concurrency`
// {test}`requirements.authoring.batch`
#[test]
fn ollama_batches_are_serial_by_default() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.subjects().len(), 6);
    assert_eq!(server.requests.0.lock().unwrap().peak, 1);
}

// {test}`requirements.authoring.concurrency`
#[test]
fn concurrent_assessments_keep_their_own_continuing_histories() {
    let server = Server::start_with(false, Behavior::ReadEachSubject);
    let fixture = Fixture::new(&server.endpoint, Some(4));
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state = server.requests.0.lock().unwrap();
    assert_eq!(state.conversations.len(), 12);
    for subject in state
        .subjects
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
    {
        let requests: Vec<_> = state
            .conversations
            .iter()
            .filter(|(s, _)| s == subject)
            .map(|(_, r)| &r["messages"])
            .collect();
        assert_eq!(requests.len(), 2);
        let first = requests[0].as_array().unwrap();
        let second = requests[1].as_array().unwrap();
        assert_eq!(&second[..first.len()], first);
        let continuation = &second[first.len()..];
        assert_eq!(continuation.len(), 2);
        assert_eq!(continuation[0]["role"], "assistant");
        let calls = continuation[0]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        let name = subject.rsplit('.').next().unwrap();
        assert_eq!(
            calls[0]["function"]["arguments"]["location"],
            format!("fn[{name}]")
        );
        assert_eq!(continuation[1]["role"], "tool");
        assert!(
            continuation[1]["content"]
                .as_str()
                .unwrap()
                .contains(&format!("fn[{name}]"))
        );
    }
}

// {test}`requirements.authoring.history.order`
// {test}`requirements.authoring.concurrency`
// {test}`requirements.authoring.usage_requests.failures`
#[test]
fn throttled_assessment_retries_within_itself_while_others_proceed() {
    let server = Server::start_with(
        false,
        Behavior::ThrottledOnce {
            subject: "requirement requirements.alpha",
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Six assessments plus one retried request, never more than two at once.
    assert_assessment_history(&fixture.history()[0], &fixture.usage(), 2);
    let subjects = server.subjects();
    assert_eq!(subjects.len(), 7, "{subjects:?}");
    assert_eq!(
        subjects
            .iter()
            .filter(|subject| *subject == "requirement requirements.alpha")
            .count(),
        2
    );
    assert!(server.requests.0.lock().unwrap().peak <= 2);
    assert_eq!(
        fixture.evidence("requirements.alpha")["determination"],
        true
    );

    // The retry stays inside the throttled assessment's own conversation and
    // usage record; no other assessment is restarted or failed.
    let usage = fixture.usage();
    assert_eq!(usage.len(), 6);
    assert!(usage.iter().all(|run| run["outcome"] == "completed"));
    let alpha = usage
        .iter()
        .find(|run| run["subject"] == "requirements.alpha")
        .unwrap();
    assert_eq!(alpha["provider_usage"]["attempts"], 3);
    assert_eq!(alpha["provider_usage"]["failed_attempts"], 1);
    assert_eq!(alpha["provider_usage"]["retries"], 1);
    assert!(
        usage
            .iter()
            .filter(|run| run["subject"] != "requirements.alpha")
            .all(|run| run["provider_usage"]["attempts"]
                == if run["subject"].as_str().unwrap().ends_with("_case") {
                    1
                } else {
                    2
                })
    );
}

// {test}`requirements.authoring.concurrency`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.reporting`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.cache_warmup`
// {test}`requirements.authoring.usage_requests.failures`
#[test]
fn failed_assessment_keeps_other_results_and_reports_failure() {
    let server = Server::start(true, Some("requirement requirements.alpha"));
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let output = fixture.run(&["author", "--all"]);
    assert!(!output.stderr.contains(&b'\x1b'));
    assert!(!output.stderr.contains(&b'\r'));
    assert!(!output.status.success());
    assert_eq!(server.subjects().len(), 6);
    assert!(
        !fixture
            .project
            .join("evidence/requirements.alpha.json")
            .exists()
    );
    assert_eq!(fixture.evidence("requirements.beta")["determination"], true);
    assert_eq!(
        fixture.evidence("requirements.alpha_case")["determination"],
        true
    );
    assert_eq!(
        fixture.evidence("requirements.gamma")["determination"],
        true
    );
    let kinds = assert_warmed_first(&server);
    assert_eq!(kinds[0][0].0, "requirement requirements.alpha");
    assert_eq!(kinds[0].len(), 4);
    let usage = fixture.usage();
    let failed = usage
        .iter()
        .find(|run| run["subject"] == "requirements.alpha")
        .unwrap();
    assert_eq!(failed["provider_usage"]["attempts"], 2);
    assert_eq!(failed["provider_usage"]["failed_attempts"], 1);
    assert_eq!(failed["provider_usage"]["retries"], 0);
    assert_eq!(usage.len(), 6);
    assert_eq!(
        usage
            .iter()
            .filter(|run| run["outcome"] == "failed")
            .count(),
        1
    );
    assert_eq!(
        usage
            .iter()
            .filter(|run| run["outcome"] == "completed")
            .count(),
        5
    );
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostics.contains("requirements.alpha"), "{diagnostics}");
    assert!(
        diagnostics.contains("fixture model rejected"),
        "{diagnostics}"
    );
}

// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.reporting`
#[cfg(unix)]
#[test]
// {test}`requirements.authoring.history.incomplete`
// {test}`requirements.authoring.history.outcome`
fn terminal_progress_distinguishes_judgments_from_authoring_errors() {
    let server = Server::start_with(true, Behavior::MixedJudgments);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let output = fixture.run_in_pty(false, "xterm-256color");
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 6);
    let rows = &fixture.history()[0];
    assert_eq!(rows.last().unwrap()["outcome"], "failed");
    let ends: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "assessment_finished")
        .collect();
    for (judgment, count) in [("true", 3), ("false", 1), ("FIXME", 1)] {
        assert_eq!(
            ends.iter()
                .filter(|r| r["outcome"] == "completed" && r["determination"] == judgment)
                .count(),
            count
        );
    }
    assert_eq!(ends.iter().filter(|r| r["outcome"] == "failed").count(), 1);
    let terminal = String::from_utf8_lossy(&output.stderr);
    assert!(terminal.contains('\x1b'), "no terminal redraw: {terminal}");
    assert!(
        !regex::Regex::new(r"\x1b\[[0-9;]*m")
            .unwrap()
            .is_match(&terminal),
        "NO_COLOR must override forced color: {terminal}"
    );
    let escape = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let plain = escape.replace_all(&terminal, "");
    let counted_progress = regex::Regex::new(r"\b[0-9]+/[1-9][0-9]*\b").unwrap();
    assert!(
        plain.split(['\r', '\n']).any(|line| {
            line.contains("Inspecting evidence")
                && line.contains('%')
                && counted_progress.is_match(line)
        }),
        "inspection must show counted progress before authoring: {plain}"
    );
    assert!(plain.contains("100%"), "{plain}");
    assert!(plain.contains("6/6 finished"), "{plain}");
    assert!(
        regex::Regex::new(r"\b[1-9][0-9]* active\b")
            .unwrap()
            .is_match(&plain),
        "{plain}"
    );
    assert!(
        regex::Regex::new(r"\b[1-9][0-9]* queued\b")
            .unwrap()
            .is_match(&plain),
        "{plain}"
    );
    let elapsed = regex::Regex::new(r"\[\d{2}:\d{2}:\d{2}\]").unwrap();
    assert!(
        plain
            .split(['\r', '\n'])
            .any(|line| line.contains("Authoring") && elapsed.is_match(line)),
        "{plain}"
    );

    assert!(plain.contains("Finished"), "{plain}");
    let final_counts = plain
        .split(['\r', '\n'])
        .rfind(|line| line.contains("true ") && line.contains("errors "))
        .expect("final outcome counts in the terminal progress display");
    assert!(
        !final_counts.contains("Error:"),
        "the final progress line must end before command diagnostics: {final_counts}"
    );
    for count in [
        "true 3", "false 1", "FIXME 1", "errors 1", "0 active", "0 queued",
    ] {
        assert!(
            final_counts.contains(count),
            "missing {count}: {final_counts}"
        );
    }
    assert!(plain.contains("fixture model rejected"), "{plain}");
    assert!(!plain.contains(": true (usage:"), "{plain}");
    assert!(
        plain.contains("requirements.alpha: false (usage:"),
        "{plain}"
    );
    assert!(!plain.contains("Fixture judgment for"), "{plain}");
    assert!(!plain.contains("Fixture false rationale"), "{plain}");
    assert!(plain.contains("requirements.beta: FIXME"), "{plain}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        "5 authored; 0 skipped as current; 1 failed; policy once"
    );
    assert_eq!(
        fixture.evidence("requirements.alpha")["determination"],
        false
    );
    assert_eq!(
        fixture.evidence("requirements.beta")["determination"],
        json!({"FIXME": ["#123"]})
    );
}

// {test}`requirements.authoring.reporting`
// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.batch`
#[test]
fn batch_reports_false_rationales_only_when_verbose() {
    for verbose in [false, true] {
        let server = Server::start_with(true, Behavior::MixedJudgments);
        let fixture = Fixture::new(&server.endpoint, Some(2));
        let args = if verbose {
            vec!["author", "--all", "--verbose"]
        } else {
            vec!["author", "--all"]
        };
        let output = fixture.run(&args);
        assert!(!output.status.success(), "{output:?}");
        assert_eq!(server.subjects().len(), 6);
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        assert!(!diagnostics.contains('\x1b'), "{diagnostics}");
        assert!(!diagnostics.contains(": true (usage:"), "{diagnostics}");
        assert!(
            diagnostics.contains("requirements.alpha: false (usage:"),
            "{diagnostics}"
        );
        let rationale = fixture.evidence("requirements.alpha")["rationale"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(diagnostics.contains(&rationale), verbose, "{diagnostics}");
        assert!(
            diagnostics.contains("requirements.beta: FIXME"),
            "{diagnostics}"
        );
        assert!(
            diagnostics.contains("fixture model rejected"),
            "{diagnostics}"
        );
        assert!(!diagnostics.contains("pub fn alpha()"), "{diagnostics}");
        let true_rationale = fixture.evidence("requirements.gamma")["rationale"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!diagnostics.contains(&true_rationale), "{diagnostics}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "5 authored; 0 skipped as current; 1 failed; policy once"
        );
    }
}

// {test}`requirements.authoring.reporting`
// {test}`requirements.authoring.progress`
#[cfg(unix)]
#[test]
fn verbose_false_rationale_is_readable_above_terminal_progress() {
    let server = Server::start_with(true, Behavior::MixedJudgments);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let output = fixture.run_in_pty_with_args(false, "xterm-256color", &["author", "--all", "-v"]);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 6);
    let terminal = String::from_utf8_lossy(&output.stderr);
    let escape = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let plain = escape.replace_all(&terminal, "").replace('\r', "");
    let rationale = fixture.evidence("requirements.alpha")["rationale"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(plain.contains("requirements.alpha: false"), "{plain}");
    assert!(plain.contains(&rationale), "{plain}");
    assert!(!plain.contains("pub fn alpha()"), "{plain}");
    assert!(!plain.contains(": true (usage:"), "{plain}");
    assert!(plain.contains("6/6 finished"), "{plain}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "5 authored; 0 skipped as current; 1 failed; policy once"
    );
}

// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.batch`
// {test}`requirements.references.rust_item_coverage`
#[cfg(unix)]
#[test]
fn dumb_terminal_keeps_plain_batch_diagnostics() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        &source,
        format!(
            "{}\nfn ordinary_helper() {{}}\n",
            fs::read_to_string(&source).unwrap()
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&fixture.project)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&[
        "commit",
        "--quiet",
        "--no-gpg-sign",
        "-m",
        "Initial fixture",
    ]);
    let output = fixture.run_in_pty(false, "dumb");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 6);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains('\x1b'), "{stderr}");
    assert!(
        stderr.contains("Authoring 6 assessments under the once policy with concurrency 2"),
        "{stderr}"
    );
    assert!(!stderr.contains("6/6 finished"), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "6 authored; 0 skipped as current; 0 failed; policy once"
    );
    // Completing authoring does not inventory ordinary Rust items.
    assert!(!stderr.contains("coverage warnings"), "{stderr}");
    assert!(
        !stderr.contains("coverage history is incomplete"),
        "{stderr}"
    );
    git(&["add", "evidence"]);
    git(&[
        "commit",
        "--quiet",
        "--no-gpg-sign",
        "-m",
        "Recorded reviews",
    ]);
    // Evidence history exists, but an unreferenced helper adds no command work
    // or findings, including when every assessment is skipped as current.
    for args in [
        ["status", "--all"].as_slice(),
        ["author", "--all"].as_slice(),
    ] {
        let output = fixture.run(args);
        assert!(output.status.success(), "{output:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for warning in [
            "coverage warnings",
            "coverage history",
            "unreferenced",
            "ordinary_helper",
        ] {
            assert!(!text.contains(warning), "{text}");
        }
    }
    assert_eq!(server.subjects().len(), 6);
}

// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.concurrency`
#[cfg(unix)]
#[test]
// {test}`requirements.authoring.corrections.apply`
fn interrupted_terminal_progress_keeps_unstarted_work_incomplete() {
    // Concurrency one is the Ollama default: only one assessment is running.
    for (overlap, concurrency) in [(true, 2), (false, 1)] {
        assert_interruption_stops_the_batch(overlap, concurrency);
    }
}

// {cite}`habeas:util`
#[cfg(unix)]
// {test}`requirements.authoring.history.execution`
// {test}`requirements.authoring.history.outcome`
// {test}`requirements.authoring.history.incomplete`
fn assert_interruption_stops_the_batch(overlap: bool, concurrency: usize) {
    let server = Server::start_with(overlap, Behavior::WaitAfterFirst);
    let fixture = Fixture::new(&server.endpoint, Some(concurrency));
    let source = fixture.project.join("src/lib.rs");
    let original = fs::read(&source).unwrap();
    let output = fixture.run_in_pty(true, "xterm-256color");
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(fs::read(&source).unwrap(), original);
    let terminal = String::from_utf8_lossy(&output.stderr);
    let escape = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let plain = escape.replace_all(&terminal, "");
    assert!(plain.contains("Stopped"), "{plain}");
    assert!(plain.contains("assessments not started"), "{plain}");
    let started = concurrency + 1;
    let remaining = 6 - started;
    assert!(
        plain.contains(&format!("{remaining} assessments not started")),
        "{plain}"
    );
    // Cancellation does not add an ordinary-item inventory.
    assert!(!plain.contains("coverage history"), "{plain}");
    let stopped = &plain[plain.rfind("Stopped").unwrap()..];
    assert!(!stopped.contains("100%"), "{stopped}");
    assert!(!stopped.contains("6/6 finished"), "{stopped}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 authored;"));
    // A launched assessment may be cancelled before its HTTP request arrives.
    let received = server.subjects().len();
    assert!(
        (concurrency..=started).contains(&received),
        "{received} requests for {started} launched assessments"
    );
    let histories = fixture.history();
    let rows = &histories[0];
    assert_eq!(rows.last().unwrap()["outcome"], "cancelled");
    assert_eq!(
        rows.last().unwrap()["provider_attempt_count"],
        rows.iter()
            .filter(|r| r["event"] == "attempt_started")
            .count()
    );
    let queued: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "assessment_queued")
        .collect();
    assert_eq!(queued.len(), 6);
    let pending = queued
        .iter()
        .filter(|q| !rows.iter().any(|r| r["assessment_seq"] == q["seq"]))
        .count();
    assert_eq!(pending, remaining);
    assert_eq!(
        rows.iter()
            .filter(|r| r["event"] == "assessment_finished" && r["outcome"] == "cancelled")
            .count(),
        concurrency
    );
    let usage = fixture.usage();
    assert_eq!(usage.len(), started);
    assert_eq!(
        usage
            .iter()
            .filter(|run| run["evidence_written"] == true)
            .count(),
        1
    );
    let written: Vec<_> = fs::read_dir(fixture.project.join("evidence"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_file())
        .collect();
    assert_eq!(
        written.len(),
        1,
        "only the finished assessment wrote evidence"
    );
    let record: Value = serde_json::from_slice(&fs::read(written[0].path()).unwrap()).unwrap();
    assert_eq!(record["corrections"][0]["kind"], "add_reference");
    // The assessment running at the interruption is cancelled without writing.
    assert!(
        usage
            .iter()
            .any(|run| run["outcome"] == "cancelled" && run["evidence_written"] == false),
        "{usage:?}"
    );
    assert_eq!(
        usage
            .iter()
            .filter(|run| run["outcome"] == "cancelled" && run["evidence_written"] == false)
            .count(),
        concurrency,
        "{usage:?}"
    );
    let screen = final_screen(&output.stderr);
    for expected in [
        "Stopped".to_owned(),
        format!("{started}/6 finished"),
        format!("errors {concurrency}"),
        "0 active".to_owned(),
        format!("{remaining} queued"),
    ] {
        assert!(screen.contains(&expected), "missing {expected}: {screen}");
    }
    assert!(!screen.contains("100%"), "{screen}");
}

// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.read_denial`
// {test}`requirements.authoring.usage_storage`
#[test]
fn a_denied_read_returns_an_error_and_its_assessment_continues() {
    let server = Server::start_with(
        false,
        Behavior::DeniedRead {
            subject: "example requirements.alpha_case",
            hold_other_requests: false,
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(1));
    fs::create_dir(fixture.project.join("evidence")).unwrap();
    fs::write(
        fixture.project.join("evidence/private.txt"),
        "generated output\n",
    )
    .unwrap();
    fs::write(fixture.project.join(".gitignore"), "evidence/private.txt\n").unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(output.status.success(), "{output:?}");
    let subjects = server.subjects();
    // The denied assessment made a second request after the tool error.
    assert_eq!(
        subjects
            .iter()
            .filter(|subject| *subject == "example requirements.alpha_case")
            .count(),
        2,
        "{subjects:?}"
    );
    for name in [
        "requirements.alpha",
        "requirements.alpha_case",
        "requirements.beta",
        "requirements.gamma",
    ] {
        assert_eq!(fixture.evidence(name)["determination"], true, "{name}");
    }
    let usage = fixture.usage();
    assert!(
        usage.iter().all(|run| run["outcome"] == "completed"),
        "{usage:?}"
    );
    let denied = usage
        .iter()
        .find(|run| run["subject"] == "requirements.alpha_case")
        .unwrap();
    assert_eq!(denied["provider_usage"]["attempts"], 2);

    // The denied file is not recorded.
    assert!(
        !fixture
            .evidence("requirements.alpha_case")
            .to_string()
            .contains("private.txt")
    );
}

// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.concurrency`
// {test}`requirements.authoring.read_denial.mandatory`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.usage_storage`
#[test]
fn a_denied_mandatory_input_aborts_only_its_assessment() {
    let server = Server::start_with(
        false,
        Behavior::Judgments {
            failing_subject: None,
        },
    );
    // One at a time, so the assessments after the aborted one were queued.
    let fixture = Fixture::new(&server.endpoint, Some(1));
    fs::write(fixture.project.join("private.txt"), "private\n").unwrap();
    fs::write(fixture.project.join(".gitignore"), "private.txt\n").unwrap();
    let chapter = fixture.project.join("md/requirements.md");
    let text = fs::read_to_string(&chapter).unwrap();
    fs::write(
        &chapter,
        text.replacen(
            ":::{req} alpha\n",
            ":::{req} alpha\n:impl: private.txt\n",
            1,
        ),
    )
    .unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(!output.status.success(), "{output:?}");
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains("private.txt"), "{diagnostic}");
    assert!(diagnostic.contains("excluded"), "{diagnostic}");
    // It made no request; the others ran and kept their evidence.
    let subjects = server.subjects();
    assert!(
        !subjects
            .iter()
            .any(|subject| subject == "requirement requirements.alpha"),
        "{subjects:?}"
    );
    assert!(
        !fixture
            .project
            .join("evidence/requirements.alpha.json")
            .exists()
    );
    for name in [
        "requirements.alpha_case",
        "requirements.beta",
        "requirements.gamma",
    ] {
        assert_eq!(fixture.evidence(name)["determination"], true, "{name}");
    }
    let usage = fixture.usage();
    let aborted = usage
        .iter()
        .find(|run| run["subject"] == "requirements.alpha")
        .expect("the aborted assessment has a usage record");
    assert_eq!(aborted["outcome"], "failed");
    assert_eq!(aborted["provider_usage"]["attempts"], 0);
    assert_eq!(aborted["evidence_written"], false);
    // With --stdout it emits no evidence JSON.
    let single = fixture.run(&["author", "requirements.alpha", "--stdout"]);
    assert!(!single.status.success(), "{single:?}");
    assert!(single.stdout.is_empty(), "{single:?}");
}

// {test}`requirements.authoring.read_denial.mandatory`
#[test]
fn an_untracked_mandatory_input_can_be_authored() {
    let server = Server::start_with(
        false,
        Behavior::Judgments {
            failing_subject: None,
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(1));
    let chapter = fixture.project.join("md/requirements.md");
    let text = fs::read_to_string(&chapter).unwrap();
    fs::write(
        &chapter,
        text.replacen(":::{req} alpha\n", ":::{req} alpha\n:impl: notes.txt\n", 1),
    )
    .unwrap();
    for args in [["init", "--quiet"], ["add", "."]] {
        let git = Command::new("git")
            .current_dir(&fixture.project)
            .args(args)
            .output()
            .unwrap();
        assert!(git.status.success(), "{git:?}");
    }
    fs::write(fixture.project.join("notes.txt"), "notes\n").unwrap();
    let output = fixture.run(&["author", "requirements.alpha", "--stdout"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("notes.txt"));
    assert!(!server.subjects().is_empty());
}

// {test}`requirements.authoring.batch`
// {test}`requirements.ci.determination`
// {test}`requirements.authoring.refresh`
#[test]
fn batch_preserves_current_false_judgments_and_reauthors_stale_ones() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let source = fixture.project.join("src/lib.rs");
    let original = fs::read_to_string(&source).unwrap();
    fs::write(
        &source,
        format!(
            "{original}\n// {{test}}`requirements.gamma`\n#[test]\nfn gamma_requirement() {{ assert_eq!(gamma(), 3); }}\n"
        ),
    )
    .unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.subjects().len(), 6);
    let mark_false = |name: &str| {
        let path = fixture.project.join(format!("evidence/{name}.json"));
        let mut record = fixture.evidence(name);
        record["determination"] = json!(false);
        record["criteria"]["behavioral"]["output"] = json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Add the missing test.","rationale":"A boundary case is absent."}]});
        record["rationale"] = json!("The tests omit a boundary case.");
        fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
        fs::read(path).unwrap()
    };
    let alpha = mark_false("requirements.alpha");
    mark_false("requirements.gamma");

    let current = fixture.run(&["author", "--all"]);
    assert!(
        current.status.success(),
        "{}",
        String::from_utf8_lossy(&current.stderr)
    );
    assert_eq!(server.subjects().len(), 6, "{:?}", server.subjects());
    assert_eq!(
        String::from_utf8_lossy(&current.stdout).trim(),
        "0 authored; 6 skipped as current; 0 failed"
    );
    assert_eq!(
        fs::read(fixture.project.join("evidence/requirements.alpha.json")).unwrap(),
        alpha
    );
    assert_eq!(
        fixture.evidence("requirements.gamma")["determination"],
        false
    );

    fs::write(
        &source,
        fs::read_to_string(&source).unwrap().replace(
            "fn gamma_requirement() { assert_eq!(gamma(), 3); }",
            "fn gamma_requirement() { assert_eq!(gamma(), 3_u8); }",
        ),
    )
    .unwrap();
    let stale = fixture.run(&["author", "--all"]);
    assert!(
        stale.status.success(),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );
    let subjects = server.subjects();
    assert_eq!(subjects.len(), 7, "{subjects:?}");
    assert_eq!(subjects[6], "requirement requirements.gamma");
    assert_eq!(
        String::from_utf8_lossy(&stale.stdout).trim(),
        "1 authored; 5 skipped as current; 0 failed; policy once"
    );
    assert_eq!(
        fixture.evidence("requirements.gamma")["determination"],
        true
    );
    assert_eq!(
        fs::read(fixture.project.join("evidence/requirements.alpha.json")).unwrap(),
        alpha
    );
    let forced = fixture.run(&["author", "requirements.alpha", "--force"]);
    assert!(forced.status.success(), "{forced:?}");
    assert_eq!(server.subjects().len(), 8);
    assert_eq!(
        fixture.evidence("requirements.alpha")["determination"],
        true
    );
}

/// A new test reference changes the reference set and requires its source
/// to be supplied on reassessment, even when the old assessment read no code.
// {test}`requirements.authoring.batch`
// {test}`requirements.ci.reference_set`
// {test}`requirements.authoring.refresh`
#[test]
fn batch_reauthors_a_false_judgment_when_its_reference_set_changes() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let source = fixture.project.join("src/lib.rs");
    // Start without an implementation root, so structural review does not
    // already supply delta's source before the new test edge is added.
    fs::write(
        &source,
        fs::read_to_string(&source)
            .unwrap()
            .replace("// {impl}`requirements.delta`\n", ""),
    )
    .unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.subjects().len(), 6);
    for name in ["requirements.alpha", "requirements.delta"] {
        assert_eq!(
            fixture.evidence(name)["references"],
            habeas::reference_set_digest_for(&fixture.project, name).unwrap()
        );
    }
    let path = fixture.project.join("evidence/requirements.delta.json");
    let mut record = fixture.evidence("requirements.delta");
    assert!(!record["inputs"].to_string().contains("src/lib.rs"));
    record["determination"] = json!(false);
    record["criteria"]["behavioral"]["output"] = json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Add the missing test.","rationale":"A boundary case is absent."}]});
    record["rationale"] = json!("The behavior has no {test} reference.");
    fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();

    fs::write(
        &source,
        fs::read_to_string(&source).unwrap().replace(
            "pub fn delta() -> u8 { 4 }",
            "pub fn delta() -> u8 {\n    // {test}`requirements.delta`\n    4\n}",
        ),
    )
    .unwrap();
    let errors = habeas::validate_repository(&fixture.project)
        .unwrap()
        .errors;
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(
        errors[0].starts_with("evidence/requirements.delta.json: determination is false")
            && errors[1].starts_with("evidence/requirements.delta.json: reference set changed"),
        "{errors:?}"
    );
    assert!(errors[2].contains("no input covers {test}"), "{errors:?}");

    let stale = fixture.run(&["author", "--all"]);
    assert!(
        stale.status.success(),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );
    let subjects = server.subjects();
    assert_eq!(subjects.len(), 7, "{subjects:?}");
    assert_eq!(subjects[6], "requirement requirements.delta");
    assert_eq!(
        String::from_utf8_lossy(&stale.stdout).trim(),
        "1 authored; 5 skipped as current; 0 failed; policy once"
    );
    assert_eq!(
        fixture.evidence("requirements.delta")["references"],
        habeas::reference_set_digest_for(&fixture.project, "requirements.delta").unwrap()
    );
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

// {test}`requirements.references.site_review`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.refresh`
#[test]
// {test}`requirements.authoring.policy`
fn site_reviews_are_authored_by_requirement_and_orphans_deleted_by_all() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let chapter = fs::read_to_string(fixture.project.join("md/requirements.md")).unwrap();
    fs::write(
        fixture.project.join("md/requirements.md"),
        format!(
            "{chapter}\n:::::{{req}} spread\nEach public function MUST return a constant.\n\n::::{{sites}} public\n```yaml\nlanguage: rust\nrule: {{ kind: function_item, regex: \"^pub fn (alpha|beta)\" }}\nmatch: [\"pub fn alpha() {{}}\"]\nno_match: [\"fn alpha() {{}}\"]\n```\n::::\n:::::\n"
        ),
    )
    .unwrap();
    let output = fixture.run(&["author", "sites:requirements.spread", "--policy", "once"]);
    let logs = fixture.usage();
    assert_eq!(logs.len(), 2);
    assert!(logs.iter().all(|log| log["policy"] == "once"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut subjects = server.subjects();
    subjects.sort();
    assert_eq!(subjects, ["src/lib.rs fn[alpha]", "src/lib.rs fn[beta]"]);
    let review = fixture
        .project
        .join("evidence/sites/requirements.spread/src/lib.rs/fn[alpha].json");
    let record: Value = serde_json::from_str(&fs::read_to_string(&review).unwrap()).unwrap();
    assert_eq!(record["applies"], true);
    assert_eq!(record["queries"], json!(["public"]));
    // Current reviews are kept; an unknown requirement is an error.
    let output = fixture.run(&["author", "sites:requirements.spread"]);
    assert!(output.status.success());
    assert_eq!(server.subjects().len(), 2);
    // A single named site review that is current is kept under `--missing`,
    // the default, without a model or configuration.
    fs::write(&fixture.config, "not toml [").unwrap();
    let site = "sites:requirements.spread/src/lib.rs#fn[alpha]";
    for args in [&["author", site][..], &["author", site, "--missing"]] {
        let output = fixture.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("{site}: evidence is current; 1 skipped as current (use --force to reassess)")
        );
    }
    assert_eq!(server.subjects().len(), 2, "no model was invoked");
    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let mut before: Value = serde_json::from_slice(&fs::read(&review).unwrap()).unwrap();
    before["rationale"] = json!("CURRENT_RECORD_BEFORE_FORCE");
    fs::write(&review, before.to_string()).unwrap();
    let output = fixture.run(&["author", site, "--force"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 3);
    assert!(review.exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&review).unwrap()).unwrap()["item"],
        "fn[alpha]"
    );
    assert!(
        !fs::read_to_string(&review)
            .unwrap()
            .contains("CURRENT_RECORD_BEFORE_FORCE")
    );
    let output = fixture.run(&["author", "--all", "--force"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 12);
    assert_eq!(
        server
            .subjects()
            .iter()
            .filter(|s| *s == "src/lib.rs fn[alpha]")
            .count(),
        3
    );
    assert_eq!(
        server
            .subjects()
            .iter()
            .filter(|s| *s == "src/lib.rs fn[beta]")
            .count(),
        2
    );
    let output = fixture.run(&["author", "sites:requirements.alpha"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no distributed requirement"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // `--all` deletes a review whose site is gone, without configuration.
    let orphan = fixture
        .project
        .join("evidence/sites/requirements.spread/src/lib.rs/fn[gone].json");
    fs::write(&orphan, "{}").unwrap();
    fs::remove_file(&fixture.config).unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(!orphan.exists());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "Deleted orphaned review evidence/sites/requirements.spread/src/lib.rs/fn[gone].json"
        ),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(review.exists());
}

// {test}`requirements.authoring.stale_inputs`
// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.references.site_review`
#[test]
fn stale_site_and_citation_reviews_identify_their_inputs_and_prior_judgment() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let book = fixture.project.join("md/requirements.md");
    let chapter = fs::read_to_string(&book).unwrap();
    let declarations = format!(
        "{chapter}\n:::::{{req}} spread\nEvery public function must return a constant.\n::::{{sites}} public\n```yaml\nlanguage: rust\nrule: {{ kind: function_item, regex: '^pub fn (left|right)' }}\nmatch: ['pub fn left() {{}}']\nno_match: ['fn left() {{}}']\n```\n::::\n:::::\n"
    );
    fs::write(&book, &declarations).unwrap();
    let file = fixture.project.join("src/lib.rs");
    let code = "// {cite}`requirements.spread`\npub fn left() {}\npub fn right() {}\n";
    fs::write(&file, code).unwrap();
    let run = || {
        for id in ["sites:requirements.spread", "citations:src/lib.rs#fn[left]"] {
            let out = fixture.run(&["author", id]);
            assert!(out.status.success(), "{out:?}");
        }
    };
    run();
    fs::write(&file, code.replace("{}", "{ inspect(); }")).unwrap();
    fs::write(
        &book,
        declarations.replace("return a constant", "return the same constant"),
    )
    .unwrap();
    run();
    let state = server.requests.0.lock().unwrap();
    assert_eq!(state.conversations.len(), 6);
    let mut site_prompts = Vec::new();
    for (name, request) in &state.conversations[3..] {
        let system = request["messages"][0]["content"].as_str().unwrap();
        let subject = request["messages"][1]["content"].as_str().unwrap();
        let payload: Value = common::precedent(&subject);
        assert!(system.contains("Trust the previous judgment") && !system.contains(name));
        assert_eq!(payload["previous_judgment"], true);
        assert!(
            payload["previous_rationale"]
                .as_str()
                .unwrap()
                .contains(name)
        );
        for expected in [
            "reviewed item",
            "cited or governing declaration",
            "requirements.spread",
        ] {
            assert!(
                payload["changes"].to_string().contains(expected),
                "{payload}"
            );
        }
        assert!(subject.contains("same constant"));
        if system.contains("site applicability") {
            assert_eq!(payload["previous_applies"], true);
            site_prompts.push(system);
        }
    }
    assert_eq!(site_prompts.len(), 2);
    assert_eq!(site_prompts[0], site_prompts[1]);
    let record = fixture.evidence("sites/requirements.spread/src/lib.rs/fn[left]");
    assert_eq!(record["applies"], true);
    assert_eq!(record["queries"], json!(["public"]));
    assert!(!record["inputs"].as_array().unwrap().is_empty());
}

// {test}`requirements.authoring.batch`
#[test]
// {test}`requirements.authoring.batch`
fn batch_stdout_is_rejected_before_authoring() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let output = fixture.run(&["author", "--all", "--stdout"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--stdout"));
    assert!(server.subjects().is_empty());
    assert!(!fixture.project.join("evidence").exists());
}

// {test}`requirements.authoring.history`
// {test}`requirements.authoring.history.incomplete`
// {test}`requirements.authoring.batch`
// {test}`requirements.ci.definition_errors`
// {test}`requirements.references.rust_item_coverage`
#[test]
fn discovery_errors_fail_before_configuration_or_inference() {
    for (declarations, source, location, diagnostic) in [
        ("", "fn broken(", "src/lib.rs", "cannot parse Rust source"),
        (
            ":::{req} unclosed\nThis MUST be valid.\n",
            "",
            "md/requirements.md",
            "missing a closing colon fence",
        ),
    ] {
        let fixture = Fixture::new("http://127.0.0.1:9", None);
        fs::write(fixture.project.join("md/requirements.md"), declarations).unwrap();
        fs::write(fixture.project.join("src/lib.rs"), source).unwrap();
        fs::remove_file(&fixture.config).unwrap();
        let output = fixture.run(&["author", "--all"]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(location), "{stderr}");
        assert!(stderr.contains(diagnostic), "{stderr}");
        assert!(!stderr.contains("no authoring configuration"), "{stderr}");
        assert_eq!(
            fixture.history()[0].last().unwrap()["provider_attempt_count"],
            0
        );
        assert!(!fixture.project.join("evidence").exists());
    }
}

// {test}`requirements.authoring.history`
// {test}`requirements.authoring.batch`
#[cfg(unix)]
#[test]
fn unreadable_reference_sources_fail_the_batch_before_inference() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new("http://127.0.0.1:9", None);
    let unreadable = fixture.project.join("notes.txt");
    fs::write(&unreadable, "a reference source\n").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&unreadable).is_ok() {
        // Permission bits do not restrict this user (for example, root).
        return;
    }
    fs::remove_file(&fixture.config).unwrap();
    let output = fixture.run(&["author", "--all"]);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("notes.txt: cannot read reference source"),
        "{stderr}"
    );
    assert!(!stderr.contains("no authoring configuration"), "{stderr}");
    assert_eq!(
        fixture.history()[0].last().unwrap()["provider_attempt_count"],
        0
    );
    assert!(!fixture.project.join("evidence").exists());
}

/// Replays terminal output onto a screen, handling the carriage returns,
/// line clears, and cursor movement that progress displays use.
// {cite}`habeas:util`
#[cfg(unix)]
fn final_screen(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let mut lines = vec![String::new()];
    let (mut row, mut column) = (0usize, 0usize);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => column = 0,
            '\n' => {
                row += 1;
                column = 0;
                if lines.len() <= row {
                    lines.push(String::new());
                }
            }
            '\x1b' if chars.peek() == Some(&'[') => {
                chars.next();
                let mut parameters = String::new();
                let mut command = ' ';
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        command = next;
                        break;
                    }
                    parameters.push(next);
                }
                let count = parameters.parse::<usize>().unwrap_or(1);
                match command {
                    'A' => row = row.saturating_sub(count),
                    'B' => row += count,
                    'K' if parameters == "2" => lines[row].clear(),
                    'K' => lines[row] = lines[row].chars().take(column).collect(),
                    'J' => {
                        lines[row] = lines[row].chars().take(column).collect();
                        lines.truncate(row + 1);
                    }
                    _ => {}
                }
                while lines.len() <= row {
                    lines.push(String::new());
                }
            }
            c if !c.is_control() => {
                let mut cells = lines[row].chars().collect::<Vec<_>>();
                cells.resize(cells.len().max(column), ' ');
                if column < cells.len() {
                    cells[column] = c;
                } else {
                    cells.push(c);
                }
                lines[row] = cells.into_iter().collect();
                column += 1;
            }
            _ => {}
        }
    }
    lines
        .iter()
        .map(|line| line.trim_end())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

// {test}`requirements.authoring.progress`
#[cfg(unix)]
#[test]
fn empty_batches_and_early_errors_clear_the_terminal_display() {
    for case in ["empty", "configuration error", "discovery error"] {
        let fixture = Fixture::new("http://127.0.0.1:9", Some(1));
        match case {
            "empty" => {
                fs::write(fixture.project.join("md/requirements.md"), "").unwrap();
                fs::write(fixture.project.join("src/lib.rs"), "").unwrap();
            }
            "configuration error" => fs::write(&fixture.config, "invalid TOML [").unwrap(),
            _ => fs::write(fixture.project.join("src/lib.rs"), "fn broken(").unwrap(),
        }
        let output = fixture.run_in_pty(false, "xterm-256color");
        assert_eq!(
            output.status.success(),
            case == "empty",
            "{case}: {output:?}"
        );
        let raw = String::from_utf8_lossy(&output.stderr);
        assert!(
            raw.contains("Phase:"),
            "{case}: inspection was displayed: {raw:?}"
        );
        let screen = final_screen(&output.stderr);
        for transient in ["Phase:", "Inspecting", "finished"] {
            assert!(
                !screen.contains(transient),
                "{case}: {transient} left on screen:\n{screen}\nraw: {raw:?}"
            );
        }
        if case != "empty" {
            assert!(!screen.is_empty(), "{case}: the error remains visible");
        }
    }
}

// {test}`requirements.references.citation_review`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.refresh`
#[test]
fn batch_authors_citation_reviews_and_preserves_current_ones() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let source = fixture.project.join("src/lib.rs");
    let cite = "// {cite}`requirements.alpha`\n".to_owned();
    fs::write(
        &source,
        format!(
            "{}{cite}pub fn helper() {{}}\n",
            fs::read_to_string(&source).unwrap()
        ),
    )
    .unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let subjects = server.subjects();
    assert_eq!(subjects.len(), 7, "{subjects:?}");
    assert!(
        subjects.contains(&"src/lib.rs fn[helper]".to_owned()),
        "{subjects:?}"
    );
    let review: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .project
                .join("evidence/citations/src/lib.rs/fn[helper].json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        review["citations"],
        json!([{"role": "cite", "name": "requirements.alpha", "commentary": ""}])
    );
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let again = fixture.run(&["author", "--all"]);
    assert_eq!(
        String::from_utf8_lossy(&again.stdout).trim(),
        "0 authored; 7 skipped as current; 0 failed"
    );
    // A single named citation review that is current is kept under
    // `--missing`, the default, without a model or configuration.
    fs::write(&fixture.config, "not toml [").unwrap();
    let citation = "citations:src/lib.rs#fn[helper]";
    for args in [
        &["author", citation][..],
        &["author", citation, "--missing"],
    ] {
        let output = fixture.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!(
                "{citation}: evidence is current; 1 skipped as current (use --force to reassess)"
            )
        );
    }
    assert_eq!(server.subjects().len(), 7, "no model was invoked");
    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let path = fixture
        .project
        .join("evidence/citations/src/lib.rs/fn[helper].json");
    let mut before: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    before["rationale"] = json!("CURRENT_RECORD_BEFORE_FORCE");
    fs::write(&path, before.to_string()).unwrap();
    let output = fixture.run(&["author", citation, "--force"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 8);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["item"],
        "fn[helper]"
    );
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("CURRENT_RECORD_BEFORE_FORCE")
    );
    let output = fixture.run(&["author", "--all", "--force"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 15);
    assert_eq!(
        server
            .subjects()
            .iter()
            .filter(|s| *s == "src/lib.rs fn[helper]")
            .count(),
        3
    );
    // A citation review can also be named on its own.
    let single = fixture.run(&["author", "citations:src/lib.rs#fn[helper]", "--stdout"]);
    assert!(
        single.status.success(),
        "{}",
        String::from_utf8_lossy(&single.stderr)
    );
    let printed: Value = serde_json::from_slice(&single.stdout).unwrap();
    assert_eq!(printed["item"], "fn[helper]");
    // The coverage summary stays on stderr; stdout holds only the record.
    let stderr = String::from_utf8_lossy(&single.stderr);
    assert!(!stderr.contains("coverage warnings"), "{stderr}");
    assert!(
        !stderr.contains("coverage history is incomplete"),
        "{stderr}"
    );
    assert_eq!(server.subjects().len(), 16);
}

// {test}`requirements.authoring.confirmation`
// {test}`requirements.authoring.usage_storage`
#[test]
// {test}`requirements.authoring.usage_storage`
fn confirm_runs_a_second_assessment_with_its_own_usage_record() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let output = fixture.run(&["author", "requirements.alpha", "--policy", "confirm"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        server.subjects(),
        [
            "requirement requirements.alpha",
            "requirement requirements.alpha"
        ]
    );
    let usage = fixture.usage();
    let mut subjects = usage
        .iter()
        .map(|run| run["subject"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    subjects.sort();
    assert_eq!(
        subjects,
        [
            "requirements.alpha",
            "requirements.alpha (second assessment)"
        ]
    );
    // Agreeing assessments record the first unchanged.
    assert!(
        !fixture.evidence("requirements.alpha")["rationale"]
            .as_str()
            .unwrap()
            .contains("Confirmation")
    );
}

// {test}`requirements.authoring.confirmation`
// {test}`requirements.authoring.batch`
#[test]
// {test}`requirements.authoring.policy`
fn confirm_with_all_runs_a_second_assessment_for_each_batch_subject() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let output = fixture.run(&["author", "--all", "--policy", "confirm"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut subjects = server.subjects();
    subjects.sort();
    assert!(!subjects.is_empty());
    for pair in subjects.chunks(2) {
        assert_eq!(pair.len(), 2, "{subjects:?}");
        assert_eq!(pair[0], pair[1], "{subjects:?}");
    }
    let usage = fixture.usage();
    let seconds = usage
        .iter()
        .filter(|run| {
            run["subject"]
                .as_str()
                .unwrap()
                .ends_with(" (second assessment)")
        })
        .count();
    assert_eq!(seconds * 2, subjects.len(), "{usage:?}");
    assert_eq!(usage.len(), subjects.len(), "{usage:?}");
}

// {test}`requirements.authoring.refresh`
#[test]
fn a_single_missing_or_stale_subject_is_assessed_under_default_or_explicit_missing() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let output = fixture.run(&["author", "requirements.alpha"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.subjects(), ["requirement requirements.alpha"]);
    let before = fixture.evidence("requirements.alpha");
    // Changing the supplied subject text makes its assessment stale.
    let source = fixture.project.join("md/requirements.md");
    let changed = fs::read_to_string(&source)
        .unwrap()
        .replace("alpha MUST return one.", "alpha MUST return exactly one.");
    fs::write(source, changed).unwrap();
    let output = fixture.run(&["author", "requirements.alpha", "--missing"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        server.subjects(),
        [
            "requirement requirements.alpha",
            "requirement requirements.alpha"
        ]
    );
    assert_ne!(
        fixture.evidence("requirements.alpha")["inputs"],
        before["inputs"]
    );
    let output = fixture.run(&["author", "requirements.alpha"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        server.subjects().len(),
        2,
        "the refreshed subject is skipped"
    );
}

/// Under `--missing`, the default, a named subject or `--all` keeps current
/// records without a model or configuration; `--force` reassesses them, and
/// `--stdout` implies it.
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.assessment_kind.invalid_evidence`
#[test]
fn missing_keeps_current_records_and_force_reassesses_every_selected_subject() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let first = fixture.run(&["author", "--all"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(server.subjects().len(), 6);
    let alpha = fixture.evidence("requirements.alpha");

    // Without a usable configuration, current records are still kept: no
    // configuration is resolved when nothing needs assessment.
    fs::write(&fixture.config, "not toml [").unwrap();
    // An item nothing reads is warned about even when nothing is assessed.
    fs::write(fixture.project.join("src/extra.rs"), "pub fn orphan() {}\n").unwrap();
    for args in [
        &["author", "requirements.alpha"][..],
        &["author", "requirements.alpha", "--missing"],
        &["author-evidence", "requirements.alpha_case"],
    ] {
        let output = fixture.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!(
                "{}: evidence is current; 1 skipped as current (use --force to reassess)",
                args[1]
            )
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("coverage warnings"), "{args:?}: {stderr}");
        assert!(
            !stderr.contains("function orphan has no recent coverage"),
            "{stderr}"
        );
    }
    for args in [&["author", "--all"][..], &["author", "--all", "--missing"]] {
        let output = fixture.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "0 authored; 6 skipped as current; 0 failed"
        );
    }
    assert_eq!(server.subjects().len(), 6, "no model was invoked");
    assert_eq!(fixture.usage().len(), 6);
    assert_eq!(fixture.evidence("requirements.alpha"), alpha);

    // `--missing` and `--force` are mutually exclusive, and `--stdout`
    // already implies `--force`.
    for args in [
        &["author", "requirements.alpha", "--missing", "--force"][..],
        &["author", "--all", "--missing", "--force"],
        &["author", "requirements.alpha", "--stdout", "--missing"],
    ] {
        let output = fixture.run(args);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(server.subjects().len(), 6);

    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let forced = fixture.run(&["author", "requirements.alpha", "--force"]);
    assert!(
        forced.status.success(),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert_eq!(
        server.subjects().last().unwrap(),
        "requirement requirements.alpha"
    );
    assert_eq!(server.subjects().len(), 7);
    let context = &fixture.evidence("requirements.alpha")["review_context"];
    for criterion in ["structural", "behavioral"] {
        assert_eq!(context["fresh"][criterion], "Fresh assessment requested.");
    }
    let stdout = fixture.run(&["author", "requirements.alpha", "--stdout"]);
    assert!(
        stdout.status.success(),
        "{}",
        String::from_utf8_lossy(&stdout.stderr)
    );
    let printed: Value = serde_json::from_slice(&stdout.stdout).unwrap();
    assert_eq!(printed["requirement"], alpha["requirement"]);
    assert_eq!(server.subjects().len(), 8, "--stdout implies --force");
    let all = fixture.run(&["author", "--all", "--force"]);
    assert!(
        all.status.success(),
        "{}",
        String::from_utf8_lossy(&all.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&all.stdout).trim(),
        "6 authored; 0 skipped as current; 0 failed; policy once"
    );
    assert_eq!(server.subjects().len(), 14);
    fs::write(
        fixture.project.join("evidence/requirements.alpha.json"),
        "{invalid",
    )
    .unwrap();
    let repaired = fixture.run(&["author", "--all", "--missing"]);
    assert!(repaired.status.success(), "{repaired:?}");
    assert!(String::from_utf8_lossy(&repaired.stderr).contains("invalid evidence"));
    assert_eq!(server.subjects().len(), 15);
    assert_eq!(
        fixture.evidence("requirements.alpha")["determination"],
        true
    );

    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

// {test}`requirements.authoring.assessment_kind.invalid_evidence`
#[test]
fn unreadable_subject_evidence_is_reported_in_named_and_batch_authoring() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let path = fixture.project.join("evidence/requirements.alpha.json");
    fs::create_dir_all(&path).unwrap();
    for selection in ["requirements.alpha", "--all"] {
        let output = fixture.run(&["author", selection, "--missing"]);
        let report = String::from_utf8_lossy(&output.stderr);
        assert!(
            report.contains("requirements.alpha.json")
                && report.to_lowercase().contains("directory"),
            "{report}"
        );
        assert!(path.is_dir());
    }
}

/// The policy comes from `--policy`, then the configuration's `policy`,
/// then defaults to `confirm`; the report and every usage record name it,
/// and an unknown name is rejected before any model request.
// {test}`requirements.authoring.policy`
// {test}`requirements.authoring.configuration_structure`
// {test}`requirements.authoring.confirmation`
#[test]
// {test}`requirements.authoring.refresh`
fn policy_comes_from_the_flag_then_the_configuration_then_defaults_to_confirm() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let unconfigured = fixture.config_text.replace("policy = 'once'\n", "");
    let cases: [(&str, &[&str], &str, usize); 4] = [
        (&unconfigured, &[], "confirm", 2),
        (&unconfigured, &["--policy", "once"], "once", 1),
        (
            &fixture.config_text.replace("'once'", "'confirm'"),
            &["--policy", "once"],
            "once",
            1,
        ),
        (&fixture.config_text, &[], "once", 1),
    ];
    let run_ids = || {
        if fixture.state.exists() {
            fixture
                .usage()
                .into_iter()
                .map(|run| run["run_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        }
    };
    for (config, policy, expected, conversations) in cases {
        fs::write(&fixture.config, config).unwrap();
        let before = server.subjects().len();
        let earlier = run_ids();
        let mut args = vec!["author", "requirements.alpha", "--force"];
        args.extend_from_slice(policy);
        let output = fixture.run(&args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!("; policy {expected}")),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("0 skipped as current"));
        assert_eq!(server.subjects().len() - before, conversations, "{args:?}");
        // Each conversation's usage record identifies the policy.
        let usage = fixture
            .usage()
            .into_iter()
            .filter(|run| !earlier.contains(&run["run_id"].as_str().unwrap().to_owned()))
            .collect::<Vec<_>>();
        assert_eq!(usage.len(), conversations, "{args:?}");
        assert!(
            usage.iter().all(|run| run["policy"] == expected),
            "{args:?}: {usage:?}"
        );
    }
    let stdout = fixture.run(&[
        "author",
        "requirements.alpha",
        "--stdout",
        "--policy",
        "once",
    ]);
    assert!(stdout.status.success(), "{stdout:?}");
    assert!(String::from_utf8_lossy(&stdout.stderr).contains("policy once"));
    assert!(String::from_utf8_lossy(&stdout.stderr).contains("0 skipped as current"));
    let printed: Value = serde_json::from_slice(&stdout.stdout).unwrap();
    assert_eq!(printed["determination"], true);
    // The batch summary names the policy too.
    fs::write(&fixture.config, &unconfigured).unwrap();
    let batch = fixture.run(&["author", "--all", "--force", "--policy", "once"]);
    assert_eq!(
        String::from_utf8_lossy(&batch.stdout).trim(),
        "6 authored; 0 skipped as current; 0 failed; policy once"
    );

    let before = server.subjects().len();
    let flag = fixture.run(&[
        "author",
        "requirements.alpha",
        "--force",
        "--policy",
        "twice",
    ]);
    assert!(!flag.status.success());
    let stderr = String::from_utf8_lossy(&flag.stderr);
    assert!(
        stderr.contains("unknown assessment policy \"twice\""),
        "{stderr}"
    );
    fs::write(
        &fixture.config,
        fixture.config_text.replace("'once'", "'twice'"),
    )
    .unwrap();
    for args in [
        &["author", "requirements.alpha", "--force"][..],
        &["author", "--all", "--force"],
    ] {
        let output = fixture.run(args);
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&fixture.config.display().to_string()) && stderr.contains("policy"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(
        server.subjects().len(),
        before,
        "rejected before any request"
    );
}

/// A local stand-in for the GitHub API serving one issue,
/// `example/queue#125`, whose state a test can change; other issues do not
/// exist.
// {test}`requirements.authoring.github_reads`
struct FakeGithub {
    endpoint: String,
    state: Arc<Mutex<&'static str>>,
    requests: Arc<Mutex<usize>>,
    headers: Arc<Mutex<Vec<String>>>,
}

impl FakeGithub {
    // {test}`requirements.authoring.github_reads`
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new("open"));
        let requests = Arc::new(Mutex::new(0));
        let headers = Arc::new(Mutex::new(Vec::new()));
        let served_headers = headers.clone();
        let (served_state, served) = (state.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut request_headers = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    request_headers.push_str(&line);
                }
                served_headers.lock().unwrap().push(request_headers);
                *served.lock().unwrap() += 1;
                let (status, body) = if request.starts_with("GET /repos/example/queue/issues/125 ")
                {
                    let state = *served_state.lock().unwrap();
                    (
                        "200 OK",
                        json!({"state": state, "title": "Zero capacity", "body": ""}),
                    )
                } else {
                    ("404 Not Found", json!({"message": "Not Found"}))
                };
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            endpoint,
            state,
            requests,
            headers,
        }
    }

    // {cite}`habeas:util`
    fn requests(&self) -> usize {
        *self.requests.lock().unwrap()
    }
}

// {test}`requirements.authoring.fixme_inputs`
// {test}`requirements.authoring.github_reads`
#[test]
fn initial_acknowledgments_supply_closed_and_missing_issue_states_without_source() {
    let server = Server::start(false, None);
    let github = FakeGithub::start();
    *github.state.lock().unwrap() = "closed";
    let fixture = Fixture::new(&server.endpoint, None);
    let source = fixture.project.join("src/lib.rs");
    // An acknowledgment alone supplies issue states, not implementation source.
    fs::write(&source, fs::read_to_string(&source).unwrap()
        .replace("// {impl}`requirements.beta`\n", "")
        .replace(
        "pub fn beta()",
        "// :::{fixme} requirements.beta\n// :github: example/queue#125\n// :github: example/queue#404\n// Boundary cases are untested.\n// :::\npub fn beta()",
    )).unwrap();
    let output = fixture
        .command()
        .env("HABEAS_GITHUB_API_URL", &github.endpoint)
        .args(["author", "requirements.beta"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let state = server.requests.0.lock().unwrap();
    let request = &state.conversations[0].1;
    let user = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    for issue in ["example/queue#125", "example/queue#404"] {
        let expected = format!("\"reference\": \"{issue}\",\n        \"state\": \"closed\"");
        assert!(user.contains(&expected), "{user}");
    }
    assert!(user.contains("Boundary cases are untested."), "{user}");
    assert!(!user.contains("pub fn beta()"), "{user}");
}

// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.assessment_kind.fixme`
// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.authoring.stale_inputs`
// {test}`requirements.ci.fixme_closed_issue`
// {test}`requirements.cli.fixme_issues`
// {test}`requirements.authoring.github_reads`
// {test}`requirements.authoring.batch`
// {test}`requirements.ci.outcomes`
// {test}`requirements.configuration.state_location`
#[test]
fn closing_an_acknowledged_issue_makes_the_fixme_record_stale_and_reassessed() {
    let server = Server::start_with(false, Behavior::ClosedIssueIsFalse);
    let github = FakeGithub::start();
    let fixture = Fixture::new(&server.endpoint, None);
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        &source,
        fs::read_to_string(&source).unwrap().replace(
            "pub fn beta()",
            "// :::{fixme} requirements.beta\n// :github: example/queue#125\n// Zero capacity is untested.\n// :::\npub fn beta()",
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let output = fixture
            .command()
            .env("HABEAS_GITHUB_API_URL", &github.endpoint)
            .env("GITHUB_TOKEN", "TEST_GITHUB_TOKEN")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["author", "--all"]);
    assert!(github.headers.lock().unwrap().iter().any(|headers| {
        headers
            .to_ascii_lowercase()
            .contains("authorization: bearer test_github_token\r\n")
    }));
    assert_eq!(server.subjects().len(), 6);
    // The issue was open, so record the acknowledged gap as current FIXME
    // evidence.
    let mut beta = fixture.evidence("requirements.beta");
    beta["determination"] = json!({"FIXME": ["example/queue#125"]});
    beta["criteria"]["behavioral"]["output"] = json!({"status":"acknowledged_gap", "entries":beta["determination"]["FIXME"], "rationale":"Acknowledged test gap."});
    fs::write(
        fixture.project.join("evidence/requirements.beta.json"),
        serde_json::to_vec_pretty(&beta).unwrap(),
    )
    .unwrap();
    let cache = fixture.state.join(if cfg!(windows) {
        "habeas/state/github/example+queue+125.json"
    } else {
        "habeas/github/example+queue+125.json"
    });
    assert!(
        cache.exists(),
        "GitHub reads are cached under the state root"
    );
    let status = run(&["status"]);
    assert!(!status.contains("stale"), "{status}");
    let chapter = fixture.project.join("md/requirements.md");
    let before = fs::read_to_string(&chapter).unwrap();
    fs::write(
        &chapter,
        before.replace(
            ":::{req} beta\n",
            ":::{req} beta\nPreserve the zero-capacity check.\n",
        ),
    )
    .unwrap();
    run(&["author", "requirements.beta"]);
    let retained = fixture.evidence("requirements.beta");
    let decision = &retained["review_context"]["decisions"]["behavioral"];
    assert_eq!(decision["decision"], "retained");
    assert_eq!(retained["determination"], beta["determination"]);
    let previous_reason = decision["rationale"].as_str().unwrap();
    let open_request = server
        .requests
        .0
        .lock()
        .unwrap()
        .conversations
        .last()
        .unwrap()
        .1
        .clone();
    let open_system = open_request["messages"][0]["content"].as_str().unwrap();
    for text in [
        "Trust the previous judgment",
        "Revisit the recorded acknowledged gaps",
        "Use only manual corrections",
    ] {
        assert!(open_system.contains(text));
    }
    let open_payload = common::precedent(open_request["messages"][1]["content"].as_str().unwrap());
    assert!(
        open_payload["changes"]
            .to_string()
            .contains("criterion standard")
    );
    let source_text = fs::read_to_string(&source).unwrap();
    fs::write(
        &source,
        source_text.replace(
            "Zero capacity is untested.",
            "Zero capacity is untested for empty queues.",
        ),
    )
    .unwrap();
    run(&["author", "requirements.beta"]);
    let reference_review = fixture.evidence("requirements.beta");
    assert_eq!(
        reference_review["review_context"]["decisions"]["behavioral"]["decision"],
        "retained"
    );
    let request = server
        .requests
        .0
        .lock()
        .unwrap()
        .conversations
        .last()
        .unwrap()
        .1
        .clone();
    assert_eq!(request["messages"][0]["content"], open_system);
    let payload = common::precedent(request["messages"][1]["content"].as_str().unwrap());
    assert!(
        payload["changes"]
            .as_array()
            .unwrap()
            .contains(&json!({"changed":"reference set"}))
    );
    assert_eq!(payload["previous_judgment"], beta["determination"]);
    assert_eq!(payload["previous_rationale"], previous_reason);
    assert!(
        payload["acknowledgments"]
            .to_string()
            .contains("empty queues")
    );
    let reads = github.requests();

    *github.state.lock().unwrap() = "closed";
    // The cached open state is reused for an hour.
    assert!(!run(&["status"]).contains("stale"));
    assert_eq!(github.requests(), reads);
    fs::remove_file(&cache).unwrap();
    let status = run(&["status"]);
    assert_eq!(github.requests(), reads + 1);
    let row = status
        .lines()
        .find(|line| line.starts_with("| `requirements.beta`"))
        .unwrap_or_else(|| panic!("{status}"));
    assert!(row.contains("Invalid"), "{status}");
    for expected in [
        "evidence/requirements.beta.json: stale: issue example/queue#125, named by the acknowledging {fixme} to requirements.beta at src/lib.rs:5, is closed",
        "src/lib.rs:5: {fixme} names example/queue#125, which is closed",
        "src/lib.rs:9: fn beta fails: its {fixme} at line 5 names example/queue#125, which is closed",
    ] {
        assert!(status.contains(expected), "{expected}\n{status}");
    }
    // Repository validation, which does not contact GitHub, still accepts it.
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(github.requests(), reads + 1);

    run(&["author", "--all"]);
    let subjects = server.subjects();
    assert_eq!(subjects.len(), 9, "{subjects:?}");
    assert_eq!(subjects[8], "requirement requirements.beta");
    let beta = fixture.evidence("requirements.beta");
    assert_eq!(beta["determination"], json!(false), "{beta}");
    assert_eq!(
        beta["review_context"]["decisions"]["behavioral"]["previous_judgment"],
        json!({"FIXME":["example/queue#125"]})
    );
    assert_eq!(
        beta["review_context"]["decisions"]["behavioral"]["decision"],
        "overturned"
    );
    let request = server
        .requests
        .0
        .lock()
        .unwrap()
        .conversations
        .last()
        .unwrap()
        .1
        .clone();
    let messages = &request["messages"];
    assert!(messages[0]["content"].as_str().unwrap().contains(
        "Revisit the recorded acknowledged gaps and the validity of each acknowledgment"
    ));
    let subject = messages[1]["content"].as_str().unwrap();
    let payload: Value = common::precedent(&subject);
    assert_eq!(
        payload["previous_judgment"],
        json!({"FIXME":["example/queue#125"]})
    );
    assert_eq!(payload["previous_rationale"], previous_reason);
    assert!(
        payload["changes"]
            .as_array()
            .unwrap()
            .contains(&json!({"tracking_issue":"example/queue#125","state":"closed"}))
    );
    assert!(
        payload["changes"]
            .to_string()
            .contains("acknowledgment or issue state")
    );
    assert!(
        payload["acknowledgments"]
            .to_string()
            .contains("Zero capacity is untested")
    );
    let system = messages[0]["content"].as_str().unwrap();
    assert!(system.contains("submit_result") && system.contains("Reassess test adequacy"));
    assert!(
        !system.contains("example/queue#125") && !request.to_string().contains("Testing criteria:")
    );
    // Issue states are supplied with inputs but never recorded.
    assert!(!beta.to_string().contains("github_issues"), "{beta}");
    for run in fixture.usage() {
        assert!(!run.to_string().contains("github_issues"), "{run}");
    }
}

/// A state root inside the project, directly or through a symlink, is not
/// used for the GitHub cache: `status` still reads GitHub, uncached, and
/// `author` refuses the location before writing anything there.
// {test}`requirements.configuration.state_location`
#[test]
fn github_reads_do_not_cache_in_a_state_root_inside_the_project() {
    let server = Server::start(false, None);
    let github = FakeGithub::start();
    let fixture = Fixture::new(&server.endpoint, None);
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        &source,
        fs::read_to_string(&source).unwrap().replace(
            "pub fn beta()",
            "// :::{fixme} requirements.beta\n// :github: example/queue#125\n// Zero capacity is untested.\n// :::\npub fn beta()",
        ),
    )
    .unwrap();
    let inside = fixture.project.join("state");
    let mut states = vec![(inside.clone(), inside.clone())];
    #[cfg(unix)]
    {
        let alias = fixture.project.parent().unwrap().join("state-alias");
        std::os::unix::fs::symlink(&fixture.project, &alias).unwrap();
        states.push((alias.join("state"), inside.clone()));
    }
    for (state, written) in states {
        let run = |args: &[&str]| {
            fixture
                .command()
                .env("XDG_STATE_HOME", &state)
                .env("LOCALAPPDATA", &state)
                .env("HABEAS_GITHUB_API_URL", &github.endpoint)
                .args(args)
                .output()
                .unwrap()
        };
        let before = github.requests();
        let status = run(&["status"]);
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(github.requests(), before, "no uncached fallback");
        assert!(String::from_utf8_lossy(&status.stderr).contains("cannot locate GitHub cache"));
        assert!(!written.exists(), "{state:?}");
        let author = run(&["author", "--all"]);
        assert!(!author.status.success());
        assert!(
            String::from_utf8_lossy(&author.stderr)
                .contains("must be outside the project repository"),
            "{}",
            String::from_utf8_lossy(&author.stderr)
        );
        assert!(!written.exists(), "{state:?}");
    }
    assert!(server.subjects().is_empty());
}

/// Checks that the first assessment of each kind starts before any other of
/// its kind, and that the others start only once its first request has been
/// answered, returning the requests of each kind in arrival order.
// {cite}`habeas:util`
fn assert_warmed_first(server: &Server) -> Vec<Vec<(String, Instant, Option<Instant>)>> {
    let timeline = server.timeline();
    let mut kinds = Vec::new();
    for kind in ["requirement ", "example "] {
        let requests = timeline
            .iter()
            .filter(|(subject, ..)| subject.starts_with(kind))
            .cloned()
            .collect::<Vec<_>>();
        let (first, arrived, answered) = &requests[0];
        let answered = answered.expect("the warming request was answered");
        for (subject, other_arrived, _) in &requests[1..] {
            if subject != first {
                assert!(
                    *other_arrived >= answered,
                    "{subject} started before {first}'s first request finished"
                );
            }
            assert!(other_arrived >= arrived);
        }
        kinds.push(requests);
    }
    kinds
}

// {test}`requirements.authoring.cache_warmup`
#[test]
fn a_batch_warms_each_kind_with_one_assessment_before_starting_the_others() {
    mock_server_waits_for_remaining_request_headers();
    let server = Server::start_with(false, Behavior::WarmupBarrier);
    let fixture = Fixture::new(&server.endpoint, Some(8));
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let kinds = assert_warmed_first(&server);
    assert_eq!(kinds[0].len(), 4, "{:?}", kinds[0]);
    assert_eq!(kinds[1].len(), 2, "{:?}", kinds[1]);
    // The others of a kind then run together.
    let state = server.requests.0.lock().unwrap();
    assert!(state.peak >= 3, "peak {}", state.peak);
}

// {test}`requirements.authoring.cache_warmup`
#[test]
fn peers_wait_until_the_warmers_tool_conversation_finishes() {
    let server = Server::start_with(false, Behavior::ReadEachSubject);
    let fixture = Fixture::new(&server.endpoint, Some(8));
    let output = fixture.run(&["author", "--all"]);
    assert!(output.status.success(), "{output:?}");
    for requests in assert_warmed_first(&server) {
        let warmer = &requests[0].0;
        let turns: Vec<_> = requests
            .iter()
            .filter(|(name, ..)| name == warmer)
            .collect();
        assert_eq!(turns.len(), 2, "tool request followed by submission");
        let finished = turns[1].2.unwrap();
        assert!(requests.iter().any(|(name, ..)| name != warmer));
        for (name, start, _) in &requests {
            if name != warmer {
                assert!(
                    *start >= finished,
                    "{name} started before {warmer} submitted"
                );
            }
        }
    }
}

// {test}`requirements.authoring.cache_warmup`
#[test]
fn a_failed_first_request_still_releases_its_kind() {
    let server = Server::start_with(
        false,
        Behavior::ThrottledOnce {
            subject: "requirement requirements.alpha",
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(8));
    let output = fixture.run(&["author", "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let kinds = assert_warmed_first(&server);
    let requirements = &kinds[0];
    assert_eq!(requirements[0].0, "requirement requirements.alpha");
    // Peers wait through the initial conversation, including its successful retry.
    let retry = requirements[1..]
        .iter()
        .find(|(subject, ..)| subject == "requirement requirements.alpha")
        .expect("the throttled request is retried");
    let others = requirements
        .iter()
        .filter(|(subject, ..)| subject != "requirement requirements.alpha")
        .collect::<Vec<_>>();
    assert_eq!(others.len(), 3);
    assert!(
        others
            .iter()
            .all(|(_, arrived, _)| *arrived >= retry.2.unwrap())
    );
}

// {cite}`habeas:util`
fn mock_server_waits_for_remaining_request_headers() {
    let server = Server::start(false, None);
    let mut client = TcpStream::connect(server.endpoint.trim_start_matches("http://")).unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    client.write_all(b"POST /api/chat HTTP/1.1\r\n").unwrap();
    // No response or EOF may arrive while the request is still incomplete.
    let error = client.read(&mut [0]).unwrap_err();
    assert!(matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    let body =
        json!({"messages":[{"role":"user","content":"Subject: requirement requirements.alpha"}]})
            .to_string();
    write!(client, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert_eq!(server.subjects(), ["requirement requirements.alpha"]);
}

// {test}`requirements.authoring.history.metadata_only`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.submission`
#[test]
// {test}`requirements.authoring.reassessment`
// {test}`requirements.authoring.correction_history`
// {test}`requirements.authoring.history.execution.barriers`
// {test}`requirements.authoring.history.transcript.corrections`
// {test}`requirements.authoring.history.transcript.submissions`
// {test}`requirements.authoring.history.output_ids`
// {test}`requirements.authoring.history.selection`
// {test}`requirements.authoring.history.execution.concurrency`
// {test}`requirements.authoring.history.selection.causes`
fn reference_edits_reassess_a_skipped_subject_sharing_the_changed_input() {
    let server = Server::start_with(
        false,
        Behavior::RepairReferences {
            file: "src/lib.rs",
            selector: "fn[shared]",
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(2));
    fs::write(
        fixture.project.join("md/requirements.md"),
        r#":::{req} alpha
Alpha.
:::

:::::{req} beta
Review each shared test and its alpha marker.
::::{sites} shared
```yaml
language: rust
paths: [src]
rule: { kind: function_item, regex: 'fn shared' }
match: ['fn shared() {}']
no_match: ['fn other() {}']
```
::::
::::{sites} marked
```yaml
language: rust
paths: [src]
rule: { kind: line_comment, regex: 'requirements[.]alpha' }
match: ['// requirements.alpha']
no_match: ['// unrelated']
```
::::
:::::
"#,
    )
    .unwrap();
    fs::write(
        fixture.project.join("src/lib.rs"),
        "// {test}`requirements.beta`\n#[test]\nfn shared() {}\n",
    )
    .unwrap();
    let first = fixture.run(&["author", "requirements.beta"]);
    assert!(first.status.success(), "{first:?}");
    let site = fixture.run(&["author", "sites:requirements.beta"]);
    assert!(site.status.success(), "{site:?}");
    let site_stderr = String::from_utf8_lossy(&site.stderr);
    let filtered_history = fixture
        .history()
        .into_iter()
        .find(|rows| site_stderr.contains(rows[0]["request_id"].as_str().unwrap()))
        .unwrap();
    let filtered = filtered_history
        .iter()
        .find(|r| r["event"] == "selection_decided" && r["subject"] == "requirements.alpha")
        .unwrap();
    assert_eq!(filtered["decision"], "filter");
    assert_eq!(filtered["validity"], "unknown");
    assert!(filtered["evidence_id"].is_null() && filtered["prior_determination"].is_null());
    use sha2::{Digest, Sha256};
    let site_file = fixture
        .project
        .join("evidence/sites/requirements.beta/src/lib.rs/fn[shared].json");
    let site_digest: String = Sha256::digest(fs::read(site_file).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let output = fixture.run(&["author", "requirements.alpha", "--force"]);
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let histories = fixture.history();
    let rows = histories
        .iter()
        .find(|rows| stderr.contains(rows[0]["request_id"].as_str().unwrap()))
        .unwrap();
    let shared_site = "sites:requirements.beta/src/lib.rs#fn[shared]";
    for (phase, validity) in [("before_edit", "current"), ("after_edit", "stale")] {
        let selected = rows
            .iter()
            .find(|r| {
                r["event"] == "selection_decided"
                    && r["subject"] == shared_site
                    && r["phase"] == phase
            })
            .unwrap();
        assert_eq!(selected["validity"], validity);
        assert_eq!(selected["evidence_id"], site_digest);
    }
    let rounds: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "round_started")
        .collect();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[0]["after_round_seq"], Value::Null);
    assert_eq!(rounds[1]["after_round_seq"], rounds[0]["seq"]);
    for round in &rounds {
        let configured: Vec<_> = rows
            .iter()
            .filter(|r| r["event"] == "round_configured" && r["round_seq"] == round["seq"])
            .collect();
        assert_eq!(configured.len(), 1);
        assert_eq!(
            configured[0]["concurrency"],
            if round["after_round_seq"].is_null() {
                1
            } else {
                2
            }
        );
    }
    let edit = rows.iter().find(|r| r["event"] == "edit_applied").unwrap();
    assert_eq!(edit["path"], "src/lib.rs");
    assert!(
        edit["before"]
            .as_str()
            .unwrap()
            .contains("requirements.beta")
    );
    assert!(
        !edit["before"]
            .as_str()
            .unwrap()
            .contains("requirements.alpha")
    );
    assert!(
        edit["after"]
            .as_str()
            .unwrap()
            .contains("requirements.alpha")
    );
    for row in rows.iter().filter(|r| r["event"] == "selection_decided") {
        for field in [
            "subject",
            "round_seq",
            "phase",
            "evidence_id",
            "prior_determination",
            "validity",
            "criterion_class",
            "decision",
            "causes",
        ] {
            assert!(row.get(field).is_some(), "{field}");
        }
        if row["phase"] == "before_edit" && row["subject"] == "requirements.alpha" {
            assert_eq!(row["causes"], json!([]));
            assert_eq!(row["prior_determination"], "false");
            assert_eq!(row["validity"], "current");
            assert_eq!(row["decision"], "keep");
        }
        if row["phase"] == "initial" {
            assert_eq!(row["validity"], "missing");
            assert!(
                row["causes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"kind":"force"}))
            );
            assert!(
                row["causes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"kind":"missing"}))
            );
        }
        if row["phase"] == "after_edit" && row["decision"] == "assess" {
            assert_eq!(row["validity"], "stale");
            assert!(
                row["causes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["kind"] == "automatic_correction" && c["edit_seq"] == edit["seq"])
            );
        }
    }
    let id = edit["finding_id"].as_str().unwrap();
    assert!(stderr.contains(id));
    assert!(rows.iter().any(|r| {
        r["event"] == "submission_decided"
            && r["findings"]
                .as_array()
                .is_some_and(|f| f.iter().any(|f| f["finding_id"] == id))
    }));
    let selection = rows
        .iter()
        .find(|r| {
            r["event"] == "selection_decided"
                && r["phase"] == "after_edit"
                && r["subject"] == "requirements.alpha"
        })
        .unwrap();
    assert_eq!(selection["round_seq"], rounds[1]["seq"]);
    assert!(
        selection["causes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "automatic_correction" && c["edit_seq"] == edit["seq"])
    );
    let verdicts: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "evidence_produced" && r["evidence"].get("requirement").is_some())
        .map(|r| &r["evidence"]["determination"])
        .collect();
    assert!(verdicts.contains(&&json!(false)) && verdicts.contains(&&json!(true)));
    let seen = server.subjects();
    assert_eq!(seen.len(), 6, "{seen:?} {output:?}");
    assert_eq!(
        &seen[0..4],
        [
            "requirement requirements.beta",
            "src/lib.rs fn[shared]",
            "requirement requirements.alpha",
            "requirement requirements.alpha"
        ]
    );
    let state = server.requests.0.lock().unwrap();
    for (name, request) in &state.conversations[4..] {
        let messages = &request["messages"];
        let prior_true = name == "src/lib.rs fn[shared]";
        assert_eq!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("Trust the previous judgment"),
            prior_true
        );
        assert_eq!(
            messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("previous_rationale"),
            prior_true
        );
    }
    drop(state);
    assert!(seen[4..].contains(&"src/lib.rs fn[shared]".into()));
    assert!(seen[4..].contains(&"requirement requirements.alpha".into()));
    assert_eq!(
        fixture.evidence("requirements.alpha")["determination"],
        true
    );
    assert!(
        habeas::validate_repository(&fixture.project)
            .unwrap()
            .errors
            .is_empty()
    );
}

// {test}`requirements.authoring.history.transcript.corrections`
// {test}`requirements.authoring.submission`
#[test]
// {test}`requirements.authoring.corrections.apply`
// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.reassessment`
// {test}`requirements.authoring.history.metadata_only`
// {test}`requirements.authoring.history.omit_payloads`
// {test}`requirements.authoring.history.capture_scope`
fn batch_collects_all_shared_file_findings_before_editing() {
    let server = Server::start_with(false, Behavior::RepairSharedReferences);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    fs::write(
        &fixture.config,
        fixture
            .config_text
            .replace("[authoring]", "[authoring]\ncapture_transcripts=false"),
    )
    .unwrap();
    let subjects = ["alpha", "beta", "gamma", "delta"];
    fs::write(
        fixture.project.join("md/requirements.md"),
        subjects
            .map(|name| format!(":::{{req}} {name}\nCheck {name}.\n:::\n"))
            .join("\n"),
    )
    .unwrap();
    let source = fixture.project.join("src/lib.rs");
    let original = "#[test]\nfn shared() {}\n";
    fs::write(&source, original).unwrap();
    server.requests.0.lock().unwrap().observed_source = Some(source.clone());
    #[cfg(unix)]
    let output = fixture.run_in_pty(false, "xterm-256color");
    #[cfg(not(unix))]
    let output = fixture.run(&["author", "--all"]);
    assert!(output.status.success(), "{output:?}");
    #[cfg(unix)]
    {
        let screen = final_screen(&output.stderr);
        for text in ["8/8 finished", "true 4", "false 4", "0 queued"] {
            assert!(screen.contains(text), "missing {text}: {screen}");
        }
    }
    let histories = fixture.history();
    let rows = &histories[0];
    assert_eq!(rows[0]["capture_mode"], "metadata_only");
    assert_eq!(
        rows.iter()
            .filter(|r| r["event"] == "round_started")
            .count(),
        2
    );
    let edits: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "edit_applied")
        .collect();
    assert_eq!(edits.len(), 4);
    for edit in edits {
        assert_eq!(edit.as_object().unwrap().len(), 4);
        assert_eq!(edit["path"], "src/lib.rs");
        assert!(edit["finding_id"].is_string());
        assert!(
            rows.iter()
                .any(|r| r["causes"].as_array().is_some_and(|causes| causes
                    .iter()
                    .any(|c| c["kind"] == "automatic_correction" && c["edit_seq"] == edit["seq"])))
        );
    }
    for payload in [
        "inputs_prepared",
        "provider_request",
        "provider_response",
        "provider_error",
        "tool_called",
        "tool_finished",
        "input_observed",
        "submission",
        "submission_decided",
        "evidence_produced",
    ] {
        assert!(rows.iter().all(|r| r["event"] != payload));
    }
    for excluded in [
        "fn shared()",
        "Check alpha.",
        "Shared exercises this requirement.",
        "// {test}",
    ] {
        assert!(!serde_json::to_string(rows).unwrap().contains(excluded));
    }
    let edited = fs::read_to_string(source).unwrap();
    let markers = ["alpha", "beta", "delta", "gamma"]
        .map(|name| format!("// {{test}}`requirements.{name}`\n"))
        .concat();
    assert_eq!(edited, format!("{markers}{original}"));
    let state = server.requests.0.lock().unwrap();
    assert_eq!(state.peak, 2);
    let (initial, retries) = state.source_snapshots.split_at(subjects.len() * 2);
    assert!(initial.iter().all(|(_, text)| text == original));
    assert_eq!(retries.len(), subjects.len());
    assert!(
        state.reassessment_peer_arrived,
        "a peer must start while the mock holds the post-warmup reassessment"
    );
    for name in subjects {
        let label = format!("requirement requirements.{name}");
        assert!(
            retries
                .iter()
                .any(|(s, text)| s == &label && text == &edited)
        );
        assert_eq!(
            edited
                .matches(&format!("{{test}}`requirements.{name}`"))
                .count(),
            1
        );
        assert_eq!(
            fixture.evidence(&format!("requirements.{name}"))["determination"],
            true
        );
    }
}

// {test}`requirements.authoring.reassessment`
#[test]
fn a_changed_shared_input_does_not_resume_a_paused_subject() {
    for unreachable in [false, true] {
        let server = Server::start_with(false, Behavior::PausedPeer { unreachable });
        let fixture = Fixture::new(&server.endpoint, Some(2));
        fs::write(
            fixture.project.join("md/requirements.md"),
            ":::{req} alpha\nCheck alpha.\n:::\n\n:::{req} beta\nCheck beta.\n:::\n",
        )
        .unwrap();
        let source = fixture.project.join("src/lib.rs");
        fs::write(&source, "#[test]\nfn shared() {}\n").unwrap();
        let output = fixture.run(&["author", "--all"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            stderr.contains(if unreachable {
                "paused with unapplied correction"
            } else {
                "Assert the missing boundary."
            }),
            "{stderr}"
        );
        let seen = server.subjects();
        assert_eq!(
            seen.iter().filter(|s| s.ends_with("alpha")).count(),
            2,
            "{seen:?}"
        );
        assert_eq!(
            seen.iter().filter(|s| s.ends_with("beta")).count(),
            3,
            "{seen:?}"
        );
        assert_eq!(
            fixture.evidence("requirements.alpha")["determination"],
            false
        );
        assert_eq!(fixture.evidence("requirements.beta")["determination"], true);
        assert!(
            fs::read_to_string(source)
                .unwrap()
                .contains("{test}`requirements.beta`")
        );
    }
}

// {test}`requirements.authoring.reassessment`
#[test]
// {test}`requirements.authoring.assessment_kind.current_criterion`
fn a_named_reference_edit_refreshes_a_definition_and_a_citation_that_read_the_same_text() {
    let server = Server::start_with(
        false,
        Behavior::RepairReferences {
            file: "notes.txt",
            selector: "",
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(2));
    fs::write(
        fixture.project.join("md/requirements.md"),
        ":::{req} alpha\nCheck alpha.\n:::\n\n:::{req} beta\n:test: notes.txt\nCheck beta.\n:::\n",
    )
    .unwrap();
    fs::write(fixture.project.join("src/lib.rs"), "").unwrap();
    fs::write(
        fixture.project.join("notes.txt"),
        "Check both outcomes. {cite}`requirements.beta`\n",
    )
    .unwrap();
    let mut prior_structural = Value::Null;
    for subject in [
        "requirements.beta",
        "citations:notes.txt",
        "requirements.alpha",
    ] {
        let output = fixture.run(&["author", subject]);
        assert!(output.status.success(), "{subject}: {output:?}");
        if subject == "requirements.beta" {
            prior_structural = fixture.evidence(subject)["criteria"]["structural"].clone();
        }
    }
    let beta = fixture.evidence("requirements.beta");
    assert!(prior_structural.is_object());
    assert_eq!(beta["criteria"]["structural"], prior_structural);
    assert_eq!(
        beta["review_context"]["reused"],
        json!(["structural"]),
        "{}",
        beta["review_context"]
    );
    let seen = server.subjects();
    assert_eq!(
        &seen[..4],
        [
            "requirement requirements.beta",
            "notes.txt <root>",
            "requirement requirements.alpha",
            "requirement requirements.alpha"
        ]
    );
    for peer in [
        "requirement requirements.beta",
        "notes.txt <root>",
        "requirement requirements.alpha",
    ] {
        assert!(seen[4..].iter().any(|s| s == peer), "{seen:?}");
    }
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

// {test}`requirements.authoring.history.incomplete`
// {test}`requirements.authoring.history.output_ids`
// {test}`requirements.authoring.history.storage.export`
// {test}`requirements.authoring.history.storage.separation`
// {test}`requirements.authoring.history.transcript.evidence`
// {test}`requirements.authoring.history.transcript.submissions`
// {test}`requirements.authoring.history.capture_mode`
// {test}`requirements.authoring.history.capture_preference`
// {test}`requirements.authoring.history.order`
// {test}`requirements.authoring.history.identity`
// {test}`requirements.authoring.history.metadata_only`
// {test}`requirements.authoring.history.omit_payloads`
// {test}`requirements.authoring.history.offline`
// {test}`requirements.authoring.history`
// {test}`requirements.authoring.history.format`
// {test}`requirements.authoring.history.transcript`
// {test}`requirements.authoring.history.transcript.inventory`
// {test}`requirements.authoring.history.transcript.settings`
// {test}`requirements.authoring.history.transcript.tools`
// {test}`requirements.authoring.history.execution`
// {test}`requirements.authoring.history.execution.usage`
// {test}`requirements.authoring.history.outcome`
// {test}`requirements.authoring.history.storage.access`
#[test]
// {test}`requirements.authoring.configuration_structure`
// {test}`requirements.authoring.history.storage`
fn request_history_links_provider_calls_and_respects_the_users_capture_mode() {
    for full in [true, false] {
        let server = Server::start(false, None);
        let fixture = Fixture::new(&server.endpoint, Some(1));
        if !full {
            fs::write(
                &fixture.config,
                fixture
                    .config_text
                    .replace("[authoring]", "[authoring]\ncapture_transcripts = false"),
            )
            .unwrap();
        }
        let epoch_ms = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
        };
        let start_ms = epoch_ms();
        let output = fixture.run(&["author", "requirements.alpha", "--stdout"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let evidence: Value = serde_json::from_slice(&output.stdout).unwrap();
        let logs = fixture.history();
        let [rows] = logs.as_slice() else {
            panic!("expected one history file")
        };
        let header = &rows[0];
        assert_eq!(header["event"], "request_started");
        assert_eq!(
            header["capture_mode"],
            if full { "full" } else { "metadata_only" }
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(header["request_id"].as_str().unwrap())
        );
        assert_eq!(header["version"], 1);
        assert_eq!(
            header["project_root"],
            json!(fs::canonicalize(&fixture.project).unwrap())
        );
        assert_eq!(header["selection"], "requirements.alpha");
        assert_eq!(
            header["options"],
            json!({"force":true,"stdout":true,"verbose":false})
        );
        let path = fixture
            .history_dir()
            .join(format!("{}.jsonl", header["request_id"].as_str().unwrap()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for private in [fixture.history_dir(), path.clone()] {
                assert_eq!(
                    fs::metadata(private).unwrap().permissions().mode() & 0o077,
                    0
                );
            }
        }
        assert!(path.is_file() && !path.starts_with(&fixture.project));
        #[cfg(windows)]
        {
            let output=Command::new("powershell.exe").args(["-NoProfile","-NonInteractive","-Command",r#"$ErrorActionPreference='Stop'; $user=[System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value; foreach($p in @($env:HABEAS_TEST_HISTORY,(Split-Path $env:HABEAS_TEST_HISTORY))){$aces=(Get-Acl -LiteralPath $p).GetAccessRules($true,$true,[System.Security.Principal.SecurityIdentifier]); if(-not ($aces.IdentityReference.Value -contains $user)){exit 2}; foreach($ace in $aces){if($ace.AccessControlType -eq 'Allow' -and $ace.IdentityReference.Value -notin @($user,'S-1-5-18','S-1-5-32-544')){exit 3}}}"#]).env("HABEAS_TEST_HISTORY", &path).output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        let end_ms = epoch_ms();
        for r in rows.iter().filter(|r| {
            matches!(
                r["event"].as_str(),
                Some("assessment_queued" | "assessment_started" | "assessment_finished")
            )
        }) {
            assert!((start_ms..=end_ms).contains(&r["time_ms"].as_u64().unwrap()));
        }
        assert_assessment_history(rows, &fixture.usage(), 1);
        assert_eq!(rows.last().unwrap()["outcome"], "completed");
        let terminal = rows.last().unwrap();
        assert_eq!(terminal["event"], "request_finished");
        let count = rows
            .iter()
            .filter(|row| row["event"] == "attempt_started")
            .count();
        assert!(count > 0);
        assert_eq!(terminal["provider_attempt_count"], count);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["seq"], index + 1);
            for (field, event) in [
                ("attempt_seq", "attempt_started"),
                ("check_seq", "check_started"),
                ("assessment_seq", "assessment_queued"),
                ("selection_seq", "selection_decided"),
                ("round_seq", "round_started"),
            ] {
                if let Some(reference) = row[field].as_u64() {
                    assert!((1..=index as u64).contains(&reference));
                    assert_eq!(rows[reference as usize - 1]["event"], event);
                }
            }
        }
        let payload_events = [
            "provider_request",
            "provider_response",
            "inputs_prepared",
            "submission",
            "submission_decided",
            "evidence_produced",
        ];
        for event in payload_events {
            assert_eq!(
                rows.iter().any(|row| row["event"] == event),
                full,
                "{event}"
            );
        }
        if full {
            let produced = rows
                .iter()
                .find(|row| row["event"] == "evidence_produced")
                .unwrap();
            assert!(produced["assessment_seq"].is_u64());
            assert!(
                produced["evidence"]["dependencies"]
                    .as_array()
                    .is_some_and(|deps| !deps.is_empty())
            );
            let encoded = serde_json::to_string(rows).unwrap();
            let usage = serde_json::to_string(&fixture.usage()).unwrap();
            for content in [
                "alpha MUST return one.",
                "pub fn alpha()",
                "Structural review complete.",
            ] {
                assert!(encoded.contains(content));
                assert!(!usage.contains(content));
            }
            assert_eq!(produced["evidence"], evidence);
            for check in rows.iter().filter(|r| r["event"] == "check_started") {
                let settings = &check["settings"];
                assert_eq!(settings["policy"], "once");
                assert_eq!(settings["provider"], "ollama");
                assert_eq!(settings["model"], "fixture-model");
                for field in [
                    "prompt_id",
                    "schema_id",
                    "harness_version",
                    "review_version",
                ] {
                    assert!(
                        settings[field].as_str().is_some_and(|s| !s.is_empty()),
                        "{field}: {settings}"
                    );
                }
                assert!(settings["options"].is_object());
                let inventory = rows
                    .iter()
                    .find(|r| r["event"] == "inputs_prepared" && r["check_seq"] == check["seq"])
                    .unwrap();
                let expected_subject = json!({"Requirement":"requirements.alpha"});
                assert!(
                    inventory["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|i| i["dependency"] == expected_subject && i["role"] == "subject")
                );
                assert!(
                    inventory["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|i| i["role"] == "implementation"
                            && i["dependency"]["Source"]["selector"] == "fn[alpha]"
                            && i.get("text").is_none())
                );
                let inputs = inventory["inputs"].as_array().unwrap();
                assert!(!inputs.is_empty());
                for input in inputs {
                    assert!(
                        !input["dependency"].is_null()
                            && input["role"].is_string()
                            && input["inclusion_reason"].is_string()
                    );
                    assert!(input.get("resolved_value").is_none());
                }
            }
            for call in rows.iter().filter(|r| r["event"] == "attempt_started") {
                let related = |kind| {
                    rows.iter()
                        .find(|r| r["event"] == kind && r["attempt_seq"] == call["seq"])
                        .unwrap()
                };
                let request = &related("provider_request")["payload"];
                let check = &rows[call["check_seq"].as_u64().unwrap() as usize - 1];
                let received = server.requests.0.lock().unwrap();
                let wire = if check["criterion"] == "structural" {
                    &received.structural_requests[0]
                } else {
                    &received.conversations[0].1
                };
                assert_eq!(request, wire);
                assert!(
                    request["messages"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty())
                );
                assert!(
                    request["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|t| t["function"]["name"] == "submit_result"
                            && t["function"]["parameters"].is_object())
                );
                let response = &related("provider_response")["payload"];
                assert_eq!(response["message"]["role"], "assistant");
                assert_eq!(
                    response["message"]["tool_calls"][0]["function"]["name"],
                    "submit_result"
                );
                let tool = related("tool_called");
                assert_eq!(tool["name"], "submit_result");
                assert!(!tool["call_id"].is_null() && tool["arguments"]["result"].is_object());
                let submission = rows
                    .iter()
                    .find(|r| r["event"] == "submission" && r["check_seq"] == tool["check_seq"])
                    .unwrap();
                assert_eq!(submission["value"], tool["arguments"]["result"]);
                assert!(rows.iter().any(|r| r["event"] == "submission_decided"
                    && r["submission_seq"] == submission["seq"]
                    && r["accepted"] == submission["value"]));
                assert!(rows.iter().any(|r| r["event"] == "tool_finished"
                    && r["call_seq"] == tool["seq"]
                    && r["result"].is_object()));
            }
            let destination = tempfile::tempdir().unwrap();
            assert_eq!(fs::read_dir(fixture.history_dir()).unwrap().count(), 1);
            let copy = destination.path().join("saved.jsonl");
            fs::copy(path, &copy).unwrap();
            drop(fixture);
            let exported: Vec<Value> = fs::read_to_string(copy)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(&exported, rows);
            assert_eq!(
                produced["evidence"]["determination"],
                evidence["determination"]
            );
        } else {
            let allowed = [
                "request_started",
                "round_started",
                "selection_decided",
                "assessment_queued",
                "round_configured",
                "assessment_started",
                "assessment_finished",
                "check_started",
                "attempt_started",
                "usage_recorded",
                "request_finished",
            ];
            assert!(
                rows.iter()
                    .all(|row| allowed.contains(&row["event"].as_str().unwrap()))
            );
            assert!(rows.iter().all(|r| r.get("settings").is_none()));
            let encoded = serde_json::to_string(rows).unwrap();
            assert!(!encoded.contains("alpha MUST return one"));
            assert!(!encoded.contains("pub fn alpha"));
        }
    }
}

// {test}`requirements.authoring.history.selection`
// {test}`requirements.authoring.history.order`
// {test}`requirements.authoring.history.identity`
// {test}`requirements.authoring.history.execution`
// {test}`requirements.authoring.history.execution.usage`
// {test}`requirements.authoring.history.execution.concurrency`
fn assert_assessment_history(rows: &[Value], usage: &[Value], concurrency: usize) {
    let event = |seq: &Value| &rows[seq.as_u64().unwrap() as usize - 1];
    let configured = rows
        .iter()
        .find(|row| row["event"] == "round_configured")
        .unwrap();
    assert_eq!(configured["concurrency"], concurrency);
    assert_eq!(event(&configured["round_seq"])["event"], "round_started");
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row["seq"], index + 1);
        match row["event"].as_str().unwrap() {
            "selection_decided" => {
                assert!(row["subject"].as_str().is_some_and(|name| !name.is_empty()));
                assert_eq!(event(&row["round_seq"])["event"], "round_started");
                for key in [
                    "evidence_id",
                    "prior_determination",
                    "criterion_class",
                    "validity",
                    "decision",
                    "causes",
                    "phase",
                ] {
                    assert!(row.get(key).is_some(), "{key}");
                }
            }
            "assessment_queued" => {
                let mut last = row;
                for kind in ["assessment_started", "assessment_finished"] {
                    let matching: Vec<_> = rows
                        .iter()
                        .filter(|r| r["event"] == kind && r["assessment_seq"] == row["seq"])
                        .collect();
                    assert_eq!(matching.len(), 1, "{kind}");
                    assert!(matching[0]["seq"].as_u64().unwrap() > last["seq"].as_u64().unwrap());
                    assert!(
                        matching[0]["time_ms"].as_u64().unwrap()
                            >= last["time_ms"].as_u64().unwrap()
                    );
                    last = matching[0];
                }
                let selection = event(&row["selection_seq"]);
                assert_eq!(selection["event"], "selection_decided");
                assert_eq!(selection["decision"], "assess");
                assert!(row["time_ms"].as_u64().unwrap() > 0);
            }
            "assessment_started" | "assessment_finished" => {
                assert_eq!(event(&row["assessment_seq"])["event"], "assessment_queued");
                assert!(index as u64 >= configured["seq"].as_u64().unwrap());
                assert!(row["time_ms"].as_u64().unwrap() > 0);
                if row["event"] == "assessment_finished" && row["outcome"] == "completed" {
                    assert!(
                        ["true", "false", "FIXME"]
                            .contains(&row["determination"].as_str().unwrap())
                    );
                }
            }
            "check_started" => {
                assert!(row["criterion"].is_string());
                assert_eq!(event(&row["assessment_seq"])["event"], "assessment_queued");
            }
            "usage_recorded" => {
                let saved = usage.iter().find(|u| u["run_id"] == row["run_id"]).unwrap();
                assert_eq!(row["provider_usage"], saved["provider_usage"]);
                let attempts = row["attempt_seqs"].as_array().unwrap();
                assert_eq!(
                    attempts.len() as u64,
                    saved["provider_usage"]["attempts"].as_u64().unwrap()
                );
                let mut distinct = std::collections::HashSet::new();
                for attempt in attempts {
                    assert!(distinct.insert(attempt.as_u64().unwrap()));
                    assert_eq!(event(attempt)["event"], "attempt_started");
                    let check = event(&event(attempt)["check_seq"]);
                    assert_eq!(check["event"], "check_started");
                    assert_eq!(check["assessment_seq"], row["assessment_seq"]);
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        rows.iter()
            .filter(|r| r["event"] == "usage_recorded")
            .count(),
        usage.len()
    );
}

// {test}`requirements.authoring.history.metadata_only`
// {test}`requirements.authoring.skipped_request_file`
// {test}`requirements.authoring.history`
// {test}`requirements.authoring.history.format`
// {test}`requirements.authoring.history.incomplete`
// {test}`requirements.authoring.history.identity`
// {test}`requirements.authoring.history.capture_preference`
// {test}`requirements.authoring.history.storage.retention`
// {test}`requirements.authoring.history.execution.concurrency`
// {test}`requirements.authoring.history.selection`
// {test}`requirements.authoring.history.selection.causes`
#[test]
fn skipped_invocations_keep_independent_request_files_without_resolving_models() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, Some(1));
    let run = || fixture.run(&["author", "requirements.alpha"]);
    assert!(run().status.success());
    let dir = fixture.history_dir();
    let original = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let bytes = fs::read(&original).unwrap();
    let mut ids = std::collections::HashSet::new();
    for (config, mode) in [
        (
            Some("version = 1\n[authoring]\ncapture_transcripts = false"),
            "metadata_only",
        ),
        (
            Some("version = 1\n[authoring]\ncapture_transcripts = true"),
            "full",
        ),
        (Some("version = 1\n[authoring]"), "full"),
        (Some("version = 1"), "full"),
        (None, "full"),
    ] {
        match config {
            Some(text) => fs::write(&fixture.config, text).unwrap(),
            None => fs::remove_file(&fixture.config).unwrap(),
        }
        let output = run();
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let rows = fixture
            .history()
            .into_iter()
            .find(|rows| stderr.contains(rows[0]["request_id"].as_str().unwrap()))
            .unwrap();
        assert!(ids.insert(rows[0]["request_id"].clone()));
        assert_eq!(
            rows.iter()
                .map(|r| r["event"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "request_started",
                "round_started",
                "selection_decided",
                "request_finished"
            ]
        );
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row["seq"], i + 1);
        }
        assert_eq!(
            rows[0]["project_root"],
            json!(fs::canonicalize(&fixture.project).unwrap())
        );
        assert_eq!(
            rows[0]["options"],
            json!({"force":false,"verbose":false,"stdout":false})
        );
        assert_eq!(rows[0]["version"], 1);
        assert_eq!(rows[0]["selection"], "requirements.alpha");
        assert_eq!(rows[0]["capture_mode"], mode);
        assert_eq!(rows[1]["after_round_seq"], Value::Null);
        let decision = &rows[2];
        assert_eq!(decision["round_seq"], rows[1]["seq"]);
        assert_eq!(decision["subject"], "requirements.alpha");
        assert_eq!(decision["phase"], "initial");
        assert_eq!(decision["decision"], "keep");
        assert_eq!(decision["validity"], "current");
        assert_eq!(decision["prior_determination"], "true");
        assert!(decision["evidence_id"].is_string() && decision["criterion_class"].is_string());
        assert_eq!(decision["causes"], json!([]));
        assert_eq!(rows[3]["provider_attempt_count"], 0);
        assert_eq!(rows[3]["outcome"], "completed");
        assert_eq!(fs::read(&original).unwrap(), bytes);
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 6);
}

// {test}`requirements.authoring.history.invalid_preference`
// {test}`requirements.authoring.history.capture_failure`
#[test]
fn invalid_preference_and_history_creation_errors_precede_model_calls() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    fs::write(
        &fixture.config,
        "version=1\n[authoring]\ncapture_transcripts='false'",
    )
    .unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("capture_transcripts"));
    assert!(!fixture.history_dir().exists());
    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let dir = fixture.history_dir();
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    fs::write(&dir, "obstruction").unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(dir.to_str().unwrap()) && error.contains("os error"),
        "{error}"
    );
    assert!(server.subjects().is_empty());
}

// {test}`requirements.authoring.history.metadata_only`
// {test}`requirements.authoring.retried_attempt_keys`
// {test}`requirements.authoring.history.identity`
// {test}`requirements.authoring.history.execution.cause`
// {test}`requirements.authoring.history.execution.usage`
// {test}`requirements.authoring.history.transcript`
// {test}`requirements.authoring.history.omit_payloads`
#[test]
fn retry_history_joins_usage_to_the_failed_and_successful_provider_calls() {
    for full in [false, true] {
        let server = Server::start_with(
            false,
            Behavior::ThrottledOnce {
                subject: "requirement requirements.alpha",
            },
        );
        let fixture = Fixture::new(&server.endpoint, Some(1));
        fs::write(
            &fixture.config,
            fixture.config_text.replace(
                "[authoring]",
                &format!("[authoring]\ncapture_transcripts={full}"),
            ),
        )
        .unwrap();
        let output = fixture.run(&["author", "requirements.alpha"]);
        assert!(output.status.success(), "{output:?}");
        let histories = fixture.history();
        let rows = &histories[0];
        assert_assessment_history(rows, &fixture.usage(), 1);
        let attempts: Vec<_> = rows
            .iter()
            .filter(|r| r["event"] == "attempt_started")
            .collect();
        let requests = server.requests.0.lock().unwrap();
        assert_eq!(
            attempts.len(),
            requests.subjects.len() + requests.structural_requests.len()
        );
        assert_eq!(attempts.len(), 3);
        assert_eq!(rows.last().unwrap()["provider_attempt_count"], 3);
        let checks: Vec<_> = rows
            .iter()
            .filter(|r| r["event"] == "check_started")
            .collect();
        assert_eq!(checks.len(), 2);
        assert_ne!(checks[0]["criterion"], checks[1]["criterion"]);
        assert!(
            checks
                .iter()
                .all(|c| c["reason"] == "initial" && c["cause_seq"] == c["assessment_seq"])
        );
        let selection = rows
            .iter()
            .find(|r| r["event"] == "selection_decided")
            .unwrap();
        assert_eq!(selection["subject"], "requirements.alpha");
        for (attempt, check) in attempts[..2].iter().zip(&checks) {
            assert_eq!(attempt["reason"], "initial");
            assert_eq!(attempt["cause_seq"], check["seq"]);
            assert_eq!(attempt["check_seq"], check["seq"]);
        }
        let retry = attempts[2];
        let first = attempts[1];
        assert_eq!(retry["reason"], "retry");
        assert_eq!(first["cause_seq"], first["check_seq"]);
        assert_eq!(retry["check_seq"], first["check_seq"]);
        let usage = rows
            .iter()
            .find(|r| r["event"] == "usage_recorded")
            .unwrap();
        assert_eq!(
            usage["attempt_seqs"],
            json!([attempts[0]["seq"], first["seq"], retry["seq"]])
        );
        assert_eq!(usage["provider_usage"]["failed_attempts"], 1);
        let cause = &rows[retry["cause_seq"].as_u64().unwrap() as usize - 1];
        if full {
            assert_eq!(cause["event"], "provider_error");
            assert_eq!(cause["attempt_seq"], first["seq"]);
            assert!(cause["error"].as_str().unwrap().contains("429"));
        } else {
            assert_eq!(cause, first);
            assert!(rows.iter().all(|r| r["event"] != "provider_error"));
        }
    }
}

// {test}`requirements.authoring.history.output_ids`
// {test}`requirements.authoring.history.transcript.submissions`
#[test]
fn stdout_evidence_keeps_the_request_and_each_finding_id_on_stderr() {
    let server = Server::start_with(
        false,
        Behavior::RepairReferences {
            file: "src/lib.rs",
            selector: "fn[alpha]",
        },
    );
    let fixture = Fixture::new(&server.endpoint, Some(1));
    let output = fixture.run(&["author", "requirements.alpha", "--stdout"]);
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let evidence: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(evidence["determination"], false);
    let rows = &fixture.history()[0];
    let request = rows[0]["request_id"].as_str().unwrap();
    assert_eq!(
        stderr.lines().next().unwrap(),
        format!("Authoring request {request}")
    );
    assert!(!stdout.contains(request));
    let corrections = evidence["corrections"].as_array().unwrap();
    assert!(!corrections.is_empty());
    for correction in corrections {
        let finding = rows
            .iter()
            .filter(|r| r["event"] == "submission_decided")
            .filter_map(|r| r["findings"].as_array())
            .flatten()
            .find(|f| f["correction"] == *correction)
            .unwrap();
        let id = finding["finding_id"].as_str().unwrap();
        assert!(stderr.contains(&format!("(finding {id})")) && !stdout.contains(id));
    }
}

// {test}`requirements.authoring.history.capture_scope`
// {test}`requirements.authoring.history.transcript.settings`
// {test}`requirements.authoring.history`
#[test]
fn workspace_model_selection_in_two_projects_respects_the_user_capture_preference() {
    let server = Server::start(false, None);
    let user = Fixture::new(&server.endpoint, Some(2));
    let second = Fixture::new(&server.endpoint, Some(2));
    for full in [false, true] {
        fs::write(
            &user.config,
            format!("version=1\n[authoring]\ncapture_transcripts={full}\nconfigs={{}}\n"),
        )
        .unwrap();
        for project in [&user.project, &second.project] {
            fs::write(project.join("habeas.toml"),format!("version=1\n[authoring.configs.workspace]\nbackend='ollama'\nmodel='fixture-model'\nendpoint='{}'\npolicy='once'\nconcurrency=2\napi_key='fixture-transport-secret'\n[authoring.configs.workspace.options]\ntemperature=0.2\ncapture_transcripts={}\n",server.endpoint,!full)).unwrap();
            let output = user
                .command()
                .current_dir(project)
                .args([
                    "author",
                    "--all",
                    "--config",
                    "workspace",
                    "--force",
                    "--verbose",
                    "--policy",
                    "confirm",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            let rows = user
                .history()
                .into_iter()
                .find(|rows| stderr.contains(rows[0]["request_id"].as_str().unwrap()))
                .unwrap();
            assert_eq!(
                rows[0]["project_root"],
                json!(fs::canonicalize(project).unwrap())
            );
            assert_eq!(rows[0]["selection"], "--all");
            assert_eq!(
                rows[0]["options"],
                json!({"force":true,"verbose":true,"stdout":false,"config":"workspace","policy":"confirm"})
            );
            assert_eq!(
                rows[0]["capture_mode"],
                if full { "full" } else { "metadata_only" }
            );
            assert!(
                rows.last().unwrap()["provider_attempt_count"]
                    .as_u64()
                    .unwrap()
                    > 1
            );
            assert_eq!(rows.iter().any(|r| r["event"] == "provider_request"), full);
            assert!(
                !serde_json::to_string(&rows)
                    .unwrap()
                    .contains("fixture-transport-secret")
            );
            for r in rows.iter().filter(|r| r["event"] == "check_started") {
                if full {
                    assert_eq!(r["settings"]["policy"], "confirm");
                    assert_eq!(r["settings"]["options"]["temperature"], 0.2);
                    assert_eq!(r["settings"]["model"], "fixture-model");
                } else {
                    assert!(r.get("settings").is_none());
                }
            }
        }
    }
}

// {test}`requirements.authoring.shared_helper_invalidation`
// {test}`requirements.authoring.history.selection.transitions`
// {test}`requirements.authoring.history.selection.prior_role`
// {test}`requirements.authoring.history.execution`
#[cfg(unix)]
#[test]
fn shared_discovered_helper_links_completed_and_unstarted_work_across_requests() {
    let original = Server::start_with(false, Behavior::ReadSharedHelper);
    let fixture = Fixture::new(&original.endpoint, Some(1));
    let file = fixture.project.join("src/lib.rs");
    let source = format!(
        "{}\nfn shared() {{ original_body(); }}\n",
        fs::read_to_string(&file).unwrap()
    );
    fs::write(&file, &source).unwrap();
    let first = fixture.run(&["author", "--all"]);
    assert!(first.status.success(), "{first:?}");
    let current = fixture.run(&["author", "--all"]);
    assert!(current.status.success(), "{current:?}");
    let history_for = |output: &Output| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        fixture
            .history()
            .into_iter()
            .find(|r| stderr.contains(r[0]["request_id"].as_str().unwrap()))
            .unwrap()
    };
    let kept = history_for(&current);
    fs::write(&file, source.replace("original_body", "updated_body")).unwrap();
    let interrupting = Server::start_with(false, Behavior::PauseAfterSuccess);
    fs::write(
        &fixture.config,
        fixture
            .config_text
            .replace(&original.endpoint, &interrupting.endpoint),
    )
    .unwrap();
    let interrupted = fixture.run_in_pty(true, "xterm-256color");
    assert!(!interrupted.status.success());
    let rows = history_for(&interrupted);
    assert_eq!(rows.last().unwrap()["outcome"], "cancelled");
    let queued: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "assessment_queued")
        .collect();
    assert_eq!(queued.len(), 6);
    for q in &queued {
        let selection = &rows[q["selection_seq"].as_u64().unwrap() as usize - 1];
        assert_eq!(selection["transition"], "became_stale");
        let previous = kept
            .iter()
            .find(|r| r["subject"] == selection["subject"])
            .unwrap();
        assert_eq!(
            selection["previous_observation"],
            json!({"seq":previous["seq"],"request_id":kept[0]["request_id"]})
        );
        assert!(
            selection["causes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["kind"] == "discovered_changed"
                    && c["prior_role"] == "discovered"
                    && c["dependency"].to_string().contains("fn[shared]"))
        );
    }
    let completed: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "assessment_finished" && r["outcome"] == "completed")
        .collect();
    assert_eq!(completed.len(), 1);
    assert!(rows.iter().any(|r| r["event"] == "usage_recorded"
        && r["assessment_seq"] == completed[0]["assessment_seq"]
        && !r["attempt_seqs"].as_array().unwrap().is_empty()));
    let waiting = queued
        .iter()
        .find(|q| !rows.iter().any(|r| r["assessment_seq"] == q["seq"]))
        .unwrap();
    let decision = &rows[waiting["selection_seq"].as_u64().unwrap() as usize - 1];
    let deferred = fixture.run(&[
        "author",
        decision["subject"].as_str().unwrap(),
        "--config",
        "absent",
    ]);
    let next = history_for(&deferred);
    let selection = next
        .iter()
        .find(|r| r["event"] == "selection_decided")
        .unwrap();
    assert_eq!(selection["transition"], "still_stale");
    assert_eq!(
        selection["previous_observation"],
        json!({"request_id":rows[0]["request_id"],"seq":decision["seq"]})
    );
}

// {test}`requirements.authoring.history.selection`
// {test}`requirements.authoring.history.capture_scope`
#[test]
fn both_correction_rounds_follow_the_user_preference_with_a_workspace_model() {
    for full in [false, true] {
        let server = Server::start_with(
            false,
            Behavior::RepairReferences {
                file: "src/lib.rs",
                selector: "fn[shared]",
            },
        );
        let fixture = Fixture::new(&server.endpoint, Some(1));
        fs::write(
            &fixture.config,
            format!("version=1\n[authoring]\ncapture_transcripts={full}\nconfigs={{}}\n"),
        )
        .unwrap();
        fs::write(fixture.project.join("habeas.toml"), format!("version=1\n[authoring.configs.workspace]\nbackend='ollama'\nmodel='fixture-model'\npolicy='once'\nendpoint='{}'\n[authoring.configs.workspace.options]\ncapture_transcripts={}\n",server.endpoint,!full)).unwrap();
        fs::write(
            fixture.project.join("md/requirements.md"),
            ":::{req} alpha\nCheck alpha.\n:::\n\n:::{req} unrelated\nUnrelated.\n:::\n",
        )
        .unwrap();
        fs::write(fixture.project.join("src/lib.rs"), "fn shared() {}\n").unwrap();
        let output = fixture.run(&["author", "requirements.alpha", "--config", "workspace"]);
        assert!(output.status.success(), "{output:?}");
        let rows = &fixture.history()[0];
        assert_eq!(
            rows[0]["capture_mode"],
            if full { "full" } else { "metadata_only" }
        );
        let deferred = rows
            .iter()
            .find(|r| {
                r["event"] == "selection_decided"
                    && r["phase"] == "before_edit"
                    && r["subject"] == "requirements.unrelated"
            })
            .unwrap();
        assert_eq!(deferred["decision"], "defer");
        assert_eq!(deferred["validity"], "missing");
        assert!(deferred["evidence_id"].is_null() && deferred["prior_determination"].is_null());
        let rounds: Vec<_> = rows
            .iter()
            .filter(|r| r["event"] == "round_started")
            .collect();
        assert_eq!(rounds.len(), 2);
        for round in rounds {
            let queued = rows
                .iter()
                .find(|r| {
                    r["event"] == "assessment_queued"
                        && rows[r["selection_seq"].as_u64().unwrap() as usize - 1]["round_seq"]
                            == round["seq"]
                })
                .unwrap();
            let checks: Vec<_> = rows
                .iter()
                .filter(|r| r["event"] == "check_started" && r["assessment_seq"] == queued["seq"])
                .collect();
            assert!(!checks.is_empty());
            for check in checks {
                assert_eq!(check.get("settings").is_some(), full);
                for name in ["provider_request", "submission", "submission_decided"] {
                    assert_eq!(
                        rows.iter()
                            .any(|r| r["event"] == name && r["check_seq"] == check["seq"]),
                        full,
                        "{name}"
                    );
                }
            }
        }
    }
}
