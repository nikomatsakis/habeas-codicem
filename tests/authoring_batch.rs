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
    // Keep an assessment active between tool requests and provider retries.
    assessments: std::collections::BTreeSet<String>,
    assessment_peak: usize,
    first_pair_overlapped: bool,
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
    FalseOnly,
    #[cfg_attr(not(unix), allow(dead_code))]
    WaitAfterFirst,
    /// The subject's first request is throttled with HTTP 429.
    ThrottledOnce {
        subject: &'static str,
    },
    /// A judgment is false when the prompt shows a closed issue.
    ClosedIssueIsFalse,
    /// Hold the three post-warmup requirement requests until all arrive.
    WarmupBarrier,
    ReadEachSubject,
    ReadGithubTwice,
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
            let mut state = requests.0.lock().unwrap();
            if let Some(subject) = prompt
                .lines()
                .find_map(|line| line.strip_prefix("Subject: "))
            {
                state.assessments.insert(subject.to_owned());
                state.assessment_peak = state.assessment_peak.max(state.assessments.len());
            }
            state.structural_requests.push(request.clone());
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
    state.assessments.insert(subject.clone());
    state.assessment_peak = state.assessment_peak.max(state.assessments.len());
    arrived.notify_all();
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
    let wait_for_interrupt = matches!(behavior, Behavior::WaitAfterFirst) && !first_request;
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
    // Keep requests in flight long enough for an incorrectly unbounded batch to
    // exceed its configured concurrency, without assuming task launch order.
    thread::sleep(Duration::from_millis(40));
    let failed = matches!(behavior, Behavior::Judgments { failing_subject: Some(name) } if subject == name)
        || (matches!(behavior, Behavior::MixedJudgments)
            && subject == "example requirements.alpha_case");
    let determination = match (behavior, subject.as_str()) {
        (Behavior::MixedJudgments | Behavior::FalseOnly, "requirement requirements.alpha") => {
            json!(false)
        }
        (Behavior::FalseOnly, "requirement requirements.beta") => json!(false),
        (Behavior::WaitAfterFirst, _) => json!(false),
        (Behavior::MixedJudgments, "requirement requirements.beta") => json!({"FIXME": ["#123"]}),
        (Behavior::ClosedIssueIsFalse, _) if prompt.contains("\"state\": \"closed\"") => {
            json!(false)
        }
        (Behavior::ClosedIssueIsFalse, _)
            if system.contains("Trust the previous judgment")
                && common::precedent(&prompt)["previous_judgment"]
                    .get("FIXME")
                    .is_some() =>
        {
            common::precedent(&prompt)["previous_judgment"].clone()
        }
        _ => json!(true),
    };
    let rationale = if matches!(behavior, Behavior::MixedJudgments | Behavior::FalseOnly)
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
    } else if matches!(behavior, Behavior::ReadGithubTwice) && previous < 2 {
        json!({
            "model":"fixture-model", "created_at":"2026-01-01T00:00:00Z",
            "message":{"role":"assistant", "content":"", "tool_calls":[{
                "id":format!("github-{previous}"), "type":"function", "function":{
                    "name":"github", "arguments":{"issue":"example/queue#125"}
                }
            }]},
            "done":true, "done_reason":"stop", "prompt_eval_count":11, "eval_count":7
        })
    } else if first_for_subject && matches!(behavior, Behavior::ReadEachSubject) {
        let name = subject.rsplit('.').next().unwrap();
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
    let submitted = response["message"]["tool_calls"]
        .as_array()
        .is_some_and(|calls| {
            calls
                .iter()
                .any(|call| call["function"]["name"] == "submit_result")
        });
    if failed || (!throttled && submitted) {
        assert!(state.assessments.remove(&subject));
    }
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

// {test}`requirements.authoring.assessment_kind.fixme`
// {test}`requirements.authoring.batch.isolation`
// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.batch.cleanup`
// {test}`requirements.authoring.concurrency.execution`
// {test}`requirements.authoring.concurrency.isolation`
// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.no_work`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.reporting.stability`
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
    let mut recorded = usage
        .iter()
        .map(|run| run["subject"].as_str().unwrap())
        .collect::<Vec<_>>();
    recorded.sort();
    let subjects = server.subjects();
    let mut assessed = subjects
        .iter()
        .map(|subject| subject.split_once(' ').unwrap().1)
        .collect::<Vec<_>>();
    assessed.sort();
    assert_eq!(recorded, assessed);
    assert!(usage.iter().all(|run| run["outcome"] == "completed"
        && run["evidence_written"] == true
        && run["evidence_output"] == "file"));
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

    let orphan = fixture
        .project
        .join("evidence/citations/removed.rs/fn[old].json");
    fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    fs::write(&orphan, "obsolete review").unwrap();
    fs::write(&fixture.config, "invalid TOML [").unwrap();
    let no_op = fixture
        .command()
        .args(["author", "--all"])
        .env_remove("OPENAI_API_KEY")
        .env_remove("AWS_ACCESS_KEY_ID")
        .env_remove("AWS_SECRET_ACCESS_KEY")
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("OLLAMA_API_KEY")
        .output()
        .unwrap();
    assert!(
        no_op.status.success(),
        "{}",
        String::from_utf8_lossy(&no_op.stderr)
    );
    assert!(!orphan.exists());
    assert!(
        String::from_utf8_lossy(&no_op.stderr)
            .contains("Deleted orphaned review evidence/citations/removed.rs/fn[old].json")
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
    let forced_fixme = fixture.run(&["author", "requirements.beta", "--force"]);
    assert!(forced_fixme.status.success(), "{forced_fixme:?}");
    assert_eq!(server.subjects().len(), 8);
    assert_eq!(
        server.subjects().last().unwrap(),
        "requirement requirements.beta"
    );
    assert_ne!(fixture.evidence("requirements.beta"), beta);
    assert_eq!(fixture.evidence("requirements.beta")["determination"], true);
    for criterion in ["structural", "behavioral"] {
        assert_eq!(
            fixture.evidence("requirements.beta")["review_context"]["fresh"][criterion],
            "Fresh assessment requested."
        );
    }
    let state = server.requests.0.lock().unwrap();
    let request = &state.conversations.last().unwrap().1;
    let system = request["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("Form an independent judgment"));
    assert!(!system.contains("Trust the previous judgment"));
}

// {test}`requirements.authoring.concurrency.execution`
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

// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.authoring.batch.isolation`
// {test}`requirements.authoring.concurrency.isolation`
// {test}`requirements.authoring.concurrency`
#[test]
// {test}`requirements.authoring.batch`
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
        for request in &requests {
            let messages = request.as_array().unwrap();
            assert_eq!(messages.iter().filter(|m| m["role"] == "user").count(), 1);
            for foreign in state.subjects.iter().filter(|other| *other != subject) {
                assert!(
                    !messages[1]["content"]
                        .to_string()
                        .contains(&format!("Subject: {foreign}"))
                );
            }
        }
        let first = requests[0].as_array().unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0]["role"], "system");
        assert_eq!(first[1]["role"], "user");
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

// {test}`requirements.authoring.provider_backoff.accounting`
// {test}`requirements.authoring.concurrency.execution`
// {test}`requirements.authoring.concurrency.failures`
// {test}`requirements.authoring.concurrency.isolation`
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
    let subjects = server.subjects();
    assert_eq!(subjects.len(), 7, "{subjects:?}");
    assert_eq!(
        subjects
            .iter()
            .filter(|subject| *subject == "requirement requirements.alpha")
            .count(),
        2
    );
    {
        let state = server.requests.0.lock().unwrap();
        assert!(state.assessment_peak <= 2);
        assert!(state.assessments.is_empty());
    }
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

// {test}`requirements.authoring.batch.isolation`
// {test}`requirements.authoring.batch.outcomes`
// {test}`requirements.authoring.concurrency.failures`
// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.reporting.stability`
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

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.batch.outcomes`
// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.batch`
#[test]
fn batch_reports_every_independent_connection_failure() {
    let fixture = Fixture::new("http://127.0.0.1:9", Some(2));
    let output = fixture.run(&["author", "--all"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for subject in [
        "alpha",
        "alpha_case",
        "beta",
        "gamma",
        "gamma_case",
        "delta",
    ] {
        assert!(
            stderr
                .lines()
                .any(|line| line.starts_with(&format!("requirements.{subject}:"))
                    && line.contains("error")),
            "{stderr}"
        );
    }
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("0 authored; 0 skipped as current; 6 failed"),
        "{output:?}"
    );
    assert_eq!(
        fixture
            .usage()
            .iter()
            .filter(|run| run["outcome"] == "failed")
            .count(),
        6
    );
}

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.batch.isolation`
// {test}`requirements.authoring.batch.outcomes`
// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.progress.inspection`
// {test}`requirements.authoring.progress.lifecycle`
// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.reporting.verbose`
// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.reporting`
#[cfg(unix)]
#[test]
fn terminal_progress_distinguishes_judgments_from_authoring_errors() {
    let server = Server::start_with(true, Behavior::MixedJudgments);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let output = fixture.run_in_pty(false, "xterm-256color");
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 6);
    let terminal = String::from_utf8_lossy(&output.stderr);
    assert!(
        terminal.match_indices("Authoring").any(|(index, _)| {
            let screen = final_screen(&output.stderr[..index + "Authoring".len()]);
            screen.contains("requirements.alpha: false") && screen.contains("Authoring")
        }),
        "report was not retained above active progress: {terminal}"
    );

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

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.batch.outcomes`
// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.reporting.stability`
// {test}`requirements.authoring.reporting.verbose`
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
        for name in ["alpha", "beta", "gamma", "delta", "gamma_case"] {
            assert!(
                fixture
                    .project
                    .join(format!("evidence/requirements.{name}.json"))
                    .is_file()
            );
            assert!(fixture.evidence(&format!("requirements.{name}"))["rationale"].is_string());
        }
        assert!(
            !fixture
                .project
                .join("evidence/requirements.alpha_case.json")
                .exists()
        );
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

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.progress.lifecycle`
// {test}`requirements.authoring.reporting.verbose`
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
    assert!(
        terminal.match_indices("Authoring").any(|(index, _)| {
            let screen = final_screen(&output.stderr[..index + "Authoring".len()]);
            screen.contains("Fixture false rationale") && screen.contains("Authoring")
        }),
        "report was not retained above active progress: {terminal}"
    );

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

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.batch`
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

// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.batch.interruption`
// {test}`requirements.authoring.corrections.apply.interruption`
// {test}`requirements.authoring.progress.lifecycle`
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

// {test}`requirements.authoring.batch.isolation`
// {test}`requirements.authoring.batch.outcomes`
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
    assert!(
        server
            .requests
            .0
            .lock()
            .unwrap()
            .structural_requests
            .iter()
            .all(|request| !request
                .to_string()
                .contains("requirement requirements.alpha"))
    );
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
        "requirements.delta",
        "requirements.gamma_case",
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

// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.stale_reassessment.retention`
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
    for criterion in ["structural", "behavioral"] {
        assert_eq!(
            fixture.evidence("requirements.alpha")["review_context"]["fresh"][criterion],
            "Fresh assessment requested."
        );
    }
}

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.refresh.current`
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

    for args in [
        vec!["author", "requirements.delta", "--stale"],
        vec!["author", "--all", "--stale"],
    ] {
        let skipped = fixture.run(&args);
        assert!(skipped.status.success(), "{skipped:?}");
        assert_eq!(server.subjects().len(), 6);
        assert_eq!(fixture.evidence("requirements.delta"), record);
    }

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

// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.batch.cleanup`
// {test}`requirements.authoring.refresh.filtered_preservation`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.no_work`
// {test}`requirements.authoring.refresh.reporting`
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
            format!(
                "{site}: evidence is current or outside the selected categories; 1 skipped (use --force to reassess)"
            )
        );
    }
    assert_eq!(server.subjects().len(), 2, "no model was invoked");
    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let mut before: Value = serde_json::from_slice(&fs::read(&review).unwrap()).unwrap();
    before["rationale"] = json!("CURRENT_RECORD_BEFORE_FORCE");
    fs::write(&review, before.to_string()).unwrap();
    let output = fixture.run(&["author", site, "--force"]);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("0 skipped as current"),
        "{output:?}"
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), 3);
    assert!(review.exists());
    assert_eq!(
        fixture.evidence("sites/requirements.spread/src/lib.rs/fn[alpha]")["review_context"]["fresh"]
            ["review"],
        "Fresh assessment requested."
    );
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
    let orphan_citation = fixture
        .project
        .join("evidence/citations/removed.rs/fn[gone].json");
    fs::create_dir_all(orphan_citation.parent().unwrap()).unwrap();
    fs::write(&orphan_citation, "{}").unwrap();
    let extra_orphans = [
        "evidence/sites/requirements.spread/src/lib.rs/fn[gone_too].json",
        "evidence/citations/removed.rs/fn[gone_too].json",
    ];
    for path in extra_orphans {
        fs::write(fixture.project.join(path), "{}").unwrap();
    }

    fs::remove_file(&fixture.config).unwrap();
    let requests_before = server.subjects().len();
    let output = fixture
        .command()
        .args(["author", "--all"])
        .env_remove("OPENAI_API_KEY")
        .env_remove("OLLAMA_API_KEY")
        .env_remove("AWS_ACCESS_KEY_ID")
        .env_remove("AWS_SECRET_ACCESS_KEY")
        .env_remove("AWS_SESSION_TOKEN")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.subjects().len(), requests_before);

    assert!(!orphan.exists());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "Deleted orphaned review evidence/sites/requirements.spread/src/lib.rs/fn[gone].json"
        ),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!orphan_citation.exists());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Deleted orphaned review evidence/citations/removed.rs/fn[gone].json"),
        "{output:?}"
    );
    assert!(review.exists());
    for path in extra_orphans {
        assert!(!fixture.project.join(path).exists());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(&format!("Deleted orphaned review {path}")),
            "{output:?}"
        );
    }
    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let before = fixture.evidence("sites/requirements.spread/src/lib.rs/fn[alpha]");
    let requests_before = server.subjects().len();
    let output = fixture.run(&[
        "author",
        "sites:requirements.spread/src/lib.rs#fn[alpha]",
        "--stdout",
    ]);
    assert!(output.status.success(), "{output:?}");
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("0 skipped as current"),
        "{output:?}"
    );
    assert_eq!(
        printed["review_context"]["fresh"]["review"],
        "Fresh assessment requested."
    );
    assert_eq!(printed["file"], "src/lib.rs");
    assert_eq!(printed["item"], "fn[alpha]");
    assert_eq!(server.subjects().len(), requests_before + 1);
    assert_eq!(
        fixture.evidence("sites/requirements.spread/src/lib.rs/fn[alpha]"),
        before
    );
}

// {test}`requirements.authoring.persistence.precedent`
// {test}`requirements.authoring.stale_reassessment.scope`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.references.citation_review`
// {test}`requirements.authoring.stale_inputs.roles`
// {test}`requirements.authoring.stale_reassessment.retention`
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
        for instruction in [
            "To reverse, identify the old premise, concrete current evidence or changed obligation, and why it defeats the justification.",
            "Do not audit for missed tests, stronger assertions, edge cases or missed annotations on the original facts. Those concerns belong in a fresh audit.",
            "A hypothetical alternative implementation accepted by the same tests is insufficient by itself to invalidate a premise.",
            "Check whether the changed inputs invalidate a specific premise or conclusion under the current standard.",
            "For changed obligations check whether the old rationale establishes them.",
            "For attached roots check assumptions and assertions.",
            "For changed secondary inputs or attachments, explain their bearing on the premises the rationale relied on.",
            "Otherwise retain the decision, explicitly identifying any premise too vague to check.",
        ] {
            assert!(system.contains(instruction), "{system}");
        }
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
        let changes = payload["changes"].as_array().unwrap();
        let selector = name.split_once(' ').unwrap().1;
        let item = json!({"Source":{"resource":{"scheme":"repo","location":"src/lib.rs"},"selector":selector}});
        assert!(
            changes.iter().any(|change| change["node"] == item
                && change["current_attachment_roles"] == json!(["reviewed item"])),
            "{payload}"
        );
        assert!(
            changes.iter().any(|change| change["node"]
                == json!({"Requirement":"requirements.spread"})
                && change["current_attachment_roles"] == json!(["cited or governing declaration"])),
            "{payload}"
        );
        assert!(subject.contains("same constant"));
        if system.contains("site applicability") {
            // The governing requirement input includes its named site query.
            assert!(subject.contains("public") && subject.contains("^pub fn (left|right)"));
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

// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.filtered_preservation`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.refresh`
// {test}`requirements.references.site_review`
#[test]
fn site_group_filters_preserve_current_reviews_and_force_reassesses_every_site() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let chapter = fixture.project.join("md/requirements.md");
    fs::write(&chapter, format!("{}\n::::{{req}} spread\nEach public function MUST return a constant.\n:::{{sites}} public\n```yaml\nlanguage: rust\nrule: {{ kind: function_item, regex: '^pub fn (alpha|beta|gamma)' }}\nmatch: ['pub fn alpha() {{}}']\nno_match: ['fn alpha() {{}}']\n```\n:::\n::::\n", fs::read_to_string(&chapter).unwrap())).unwrap();
    let group = "sites:requirements.spread";
    assert!(fixture.run(&["author", group]).status.success());
    assert_eq!(server.subjects().len(), 3);
    let reviews = fixture
        .project
        .join("evidence/sites/requirements.spread/src/lib.rs");
    let current = fs::read(reviews.join("fn[gamma].json")).unwrap();
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        &source,
        fs::read_to_string(&source)
            .unwrap()
            .replace("-> u8 { 1 }", "-> u8 { 1_u8 }"),
    )
    .unwrap();
    fs::remove_file(reviews.join("fn[beta].json")).unwrap();
    let output = fixture.run(&["author", group, "--stale", "--missing"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 skipped as current"),
        "{output:?}"
    );
    let mut selected = server.subjects()[3..].to_vec();
    selected.sort();
    assert_eq!(selected, ["src/lib.rs fn[alpha]", "src/lib.rs fn[beta]"]);
    assert_eq!(fs::read(reviews.join("fn[gamma].json")).unwrap(), current);
    for name in ["alpha", "beta"] {
        let review: Value =
            serde_json::from_slice(&fs::read(reviews.join(format!("fn[{name}].json"))).unwrap())
                .unwrap();
        assert_eq!(review["determination"], true);
    }
    let output = fixture.run(&["author", group, "--force"]);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("0 skipped as current"),
        "{output:?}"
    );
    assert!(output.status.success(), "{output:?}");
    let mut selected = server.subjects()[5..].to_vec();
    selected.sort();
    assert_eq!(
        selected,
        [
            "src/lib.rs fn[alpha]",
            "src/lib.rs fn[beta]",
            "src/lib.rs fn[gamma]"
        ]
    );

    for name in ["alpha", "beta", "gamma"] {
        let record = fixture.evidence(&format!("sites/requirements.spread/src/lib.rs/fn[{name}]"));
        assert_eq!(
            record["review_context"]["fresh"]["review"],
            "Fresh assessment requested."
        );
    }
}

// {test}`requirements.authoring.batch`
#[test]
fn batch_stdout_is_rejected_before_authoring() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let output = fixture.run(&["author", "--all", "--stdout"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--stdout"));
    assert!(server.subjects().is_empty());
    assert!(!fixture.project.join("evidence").exists());
}

// {test}`requirements.authoring.batch`
// {test}`requirements.ci.definition_errors`
#[test]
// {test}`requirements.authoring.batch.discovery`
fn discovery_errors_fail_before_configuration_or_inference() {
    for (declarations, source, location, diagnostic) in [
        (
            ":::::{req} spread\nEvery function MUST comply.\n::::{sites} all\n```yaml\nlanguage: unsupported\nrule: { kind: function_item }\nmatch: [\"fn ready() {}\"]\nno_match: [\"struct Empty;\"]\n```\n::::\n:::::\n",
            "fn ready() {}",
            "md/requirements.md",
            "unknown structural search language",
        ),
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
        assert!(!fixture.state.exists());
        assert!(!fixture.project.join("evidence").exists());
    }
}

// {test}`requirements.authoring.batch`
#[cfg(unix)]
#[test]
// {test}`requirements.authoring.batch.discovery`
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
    assert!(!fixture.state.exists());
    assert!(!fixture.project.join("evidence").exists());
}

// {test}`requirements.authoring.batch`
#[cfg(unix)]
#[test]
// {test}`requirements.authoring.batch.discovery`
fn an_unreadable_site_query_source_aborts_authoring_before_configuration() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new("http://127.0.0.1:9", None);
    let chapter = fixture.project.join("md/requirements.md");
    let mut definitions = fs::read_to_string(&chapter).unwrap();
    definitions.push_str(
        r#"
::::{req} spread
Every function MUST comply.
:::{sites} all
```yaml
language: rust
rule: { kind: function_item }
match: ["fn ready() {}"]
no_match: ["struct Empty;"]
```
:::
::::
"#,
    );
    fs::write(chapter, definitions).unwrap();
    let unreadable = fixture.project.join("src/other.rs");
    fs::write(&unreadable, "fn other() {}\n").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&unreadable).is_ok() {
        return; // Permission bits do not restrict privileged users.
    }
    fs::remove_file(&fixture.config).unwrap();
    let output = fixture.run(&["author", "--all"]);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .lines()
            .any(|line| line.contains("cannot run") && line.contains("other.rs")),
        "{stderr}"
    );
    assert!(!stderr.contains("no authoring configuration"), "{stderr}");
    assert!(!fixture.state.exists());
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

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.progress.inspection`
// {test}`requirements.authoring.progress.lifecycle`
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
        if case == "empty" {
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("0 skipped as current"),
                "{output:?}"
            );
        }
        let plain = fixture.run(&["author", "--all"]);
        assert_eq!(
            screen,
            final_screen(&plain.stderr),
            "{case}: only the ordinary diagnostic remains"
        );
        if case != "empty" {
            assert!(!screen.is_empty(), "{case}: the error remains visible");
        }
    }
}

// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.filtered_preservation`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.no_work`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.submission.citation`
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
    // the default selection or `--missing`, without a model or configuration.
    fs::write(&fixture.config, "not toml [").unwrap();
    let citation = "citations:src/lib.rs#fn[helper]";
    for args in [
        &["author", citation][..],
        &["author", citation, "--missing"],
        &["author", citation, "--stale"],
        &["author", citation, "--stale", "--missing"],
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
                "{citation}: evidence is current or outside the selected categories; 1 skipped (use --force to reassess)"
            )
        );
    }
    assert_eq!(server.subjects().len(), 7, "no model was invoked");
    assert_eq!(
        serde_json::from_slice::<Value>(
            &fs::read(
                fixture
                    .project
                    .join("evidence/citations/src/lib.rs/fn[helper].json")
            )
            .unwrap()
        )
        .unwrap(),
        review
    );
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
        fixture.evidence("citations/src/lib.rs/fn[helper]")["review_context"]["fresh"]["review"],
        "Fresh assessment requested."
    );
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
        fixture.evidence("citations/src/lib.rs/fn[helper]")["review_context"]["fresh"]["review"],
        "Fresh assessment requested."
    );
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
    assert_eq!(
        printed["review_context"]["fresh"]["review"],
        "Fresh assessment requested."
    );
    assert!(String::from_utf8_lossy(&single.stderr).contains("0 skipped as current"));
    // The coverage summary stays on stderr; stdout holds only the record.
    let stderr = String::from_utf8_lossy(&single.stderr);
    assert!(!stderr.contains("coverage warnings"), "{stderr}");
    assert!(
        !stderr.contains("coverage history is incomplete"),
        "{stderr}"
    );
    assert_eq!(server.subjects().len(), 16);
    fs::write(
        fixture.project.join("md/notes.md"),
        ":::{cite} requirements.alpha\nAlpha returns one.\n:::\n",
    )
    .unwrap();
    let output = fixture.run(&["author", "--all"]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.requests.0.lock().unwrap();
    let (subject, request) = requests
        .conversations
        .iter()
        .find(|(subject, _)| subject.starts_with("md/notes.md "))
        .expect("the book passage was assessed");
    let selector = subject.strip_prefix("md/notes.md ").unwrap();
    let user = request["messages"][1]["content"].as_str().unwrap();
    assert!(
        user.contains("Review kind: book_commentary") && user.contains("Alpha returns one."),
        "{user}"
    );
    let item = if selector == "<root>" { "" } else { selector };
    let encoded = if item.is_empty() {
        "_root".to_owned()
    } else {
        item.replace('%', "%25").replace('/', "%2F")
    };
    let path = fixture
        .project
        .join(format!("evidence/citations/md/notes.md/{encoded}.json"));
    let record = common::subject_record(&path);
    assert_eq!(record["file"], "md/notes.md");
    assert_eq!(record["item"], item);
    assert_eq!(record["determination"], true);
    assert_eq!(record["citations"][0]["name"], "requirements.alpha");
}

// {test}`requirements.authoring.concurrency.isolation`
// {test}`requirements.authoring.confirmation`
// {test}`requirements.authoring.usage_storage`
#[test]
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

// {test}`requirements.authoring.concurrency.isolation`
// {test}`requirements.authoring.batch.isolation`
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
    let state = server.requests.0.lock().unwrap();
    for subject in subjects.iter().collect::<std::collections::BTreeSet<_>>() {
        let conversations: Vec<_> = state
            .conversations
            .iter()
            .filter(|(name, _)| name == subject)
            .map(|(_, request)| &request["messages"])
            .collect();
        assert_eq!(conversations.len(), 2);
        assert_eq!(conversations[0], conversations[1]);
        assert_eq!(conversations[1].as_array().unwrap().len(), 2);
        let prompt = conversations[1][1]["content"].as_str().unwrap();
        assert!(prompt.contains(&format!("Subject: {subject}")));
        for foreign in subjects.iter().filter(|other| *other != subject) {
            assert!(!prompt.contains(&format!("Subject: {foreign}")));
        }
        let name = subject.split_once(' ').unwrap().1;
        let evidence = fixture.evidence(name);
        assert_eq!(evidence["determination"], true);
        assert!(
            evidence["rationale"]
                .as_str()
                .unwrap()
                .contains(&format!("Fixture judgment for {subject};"))
        );
    }
}

// {test}`requirements.authoring.invocation.alias`
// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.refresh`
#[test]
fn a_single_missing_or_stale_subject_is_assessed_under_default_or_explicit_stale() {
    for (command, missing) in [
        ("author", false),
        ("author", true),
        ("author-evidence", true),
    ] {
        let server = Server::start(false, None);
        let fixture = Fixture::new(&server.endpoint, None);
        let mut args = vec![command, "requirements.alpha"];
        if missing {
            args.push("--missing");
        }
        let output = fixture.run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(server.subjects(), ["requirement requirements.alpha"]);
        let original = fixture.evidence("requirements.alpha");
        let mut before = original.clone();
        before["determination"] = json!(false);
        before["criteria"]["behavioral"]["output"] = json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Check the changed behavior.","rationale":"The expected behavior is not covered."}]});
        fs::write(
            fixture.project.join("evidence/requirements.alpha.json"),
            before.to_string(),
        )
        .unwrap();
        // Changing the supplied subject text makes its assessment stale.
        let source = fixture.project.join("md/requirements.md");
        let changed = fs::read_to_string(&source)
            .unwrap()
            .replace("alpha MUST return one.", "alpha MUST return exactly one.");
        fs::write(source, changed).unwrap();
        for args in [
            vec![command, "requirements.alpha", "--stale"],
            vec![command, "--all", "--stale"],
        ] {
            let output = fixture.run(&args);
            assert!(output.status.success(), "{output:?}");
            assert_eq!(server.subjects(), ["requirement requirements.alpha"]);
            assert_eq!(fixture.evidence("requirements.alpha"), before);
        }
        // The same changed input is eligible when its prior judgment was true.
        fs::write(
            fixture.project.join("evidence/requirements.alpha.json"),
            original.to_string(),
        )
        .unwrap();
        let output = fixture.run(&[command, "requirements.alpha", "--stale"]);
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
        let output = fixture.run(&[command, "requirements.alpha"]);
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

        let forced = fixture.run(&[command, "requirements.alpha", "--force"]);
        assert!(forced.status.success(), "{forced:?}");
        assert_eq!(server.subjects().len(), 3);
        assert_eq!(
            fixture.evidence("requirements.alpha")["determination"],
            true
        );
        let path = fixture.project.join("evidence/requirements.alpha.json");
        let saved = fs::read(&path).unwrap();
        let stdout = fixture.run(&[command, "requirements.alpha", "--stdout"]);
        assert!(stdout.status.success(), "{stdout:?}");
        assert_eq!(server.subjects().len(), 4);
        let printed: Value = serde_json::from_slice(&stdout.stdout).unwrap();
        assert_eq!(printed["determination"], true);
        assert_eq!(fs::read(&path).unwrap(), saved);
        fs::write(&path, before.to_string()).unwrap();
        let refreshed_false = fixture.run(&[command, "requirements.alpha"]);
        assert!(refreshed_false.status.success(), "{refreshed_false:?}");
        assert_eq!(server.subjects().len(), 5);
        assert_eq!(
            fixture.evidence("requirements.alpha")["determination"],
            true
        );
    }
}

// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.filtered_preservation`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.refresh.no_work`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.submission.stdout`
/// By default or under `--missing`, a named subject or `--all` keeps current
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
                "{}: evidence is current or outside the selected categories; 1 skipped (use --force to reassess)",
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
    let structural_before = server.requests.0.lock().unwrap().structural_requests.len();
    let forced = fixture.run(&["author", "requirements.alpha", "--force"]);
    {
        let requests = server.requests.0.lock().unwrap();
        assert_eq!(requests.structural_requests.len(), structural_before + 1);
        let system = requests.structural_requests.last().unwrap()["messages"][0]["content"]
            .as_str()
            .unwrap();
        assert!(system.contains("Assess whether implementation roots support the requirement's stated structural obligations."));
        assert!(system.contains("Form an independent judgment"));
    }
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
    let structural_before = server.requests.0.lock().unwrap().structural_requests.len();
    let stdout = fixture.run(&["author", "requirements.alpha", "--stdout"]);
    {
        let requests = server.requests.0.lock().unwrap();
        assert_eq!(requests.structural_requests.len(), structural_before + 1);
        let system = requests.structural_requests.last().unwrap()["messages"][0]["content"]
            .as_str()
            .unwrap();
        assert!(system.contains("Assess whether implementation roots support the requirement's stated structural obligations."));
        assert!(system.contains("Form an independent judgment"));
    }
    assert!(
        stdout.status.success(),
        "{}",
        String::from_utf8_lossy(&stdout.stderr)
    );
    let printed: Value = serde_json::from_slice(&stdout.stdout).unwrap();
    assert_eq!(printed["requirement"], alpha["requirement"]);
    for criterion in ["structural", "behavioral"] {
        assert_eq!(
            printed["review_context"]["fresh"][criterion],
            "Fresh assessment requested."
        );
    }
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
    for name in [
        "alpha",
        "beta",
        "gamma",
        "delta",
        "alpha_case",
        "gamma_case",
    ] {
        let record = fixture.evidence(&format!("requirements.{name}"));
        let fresh = record["review_context"]["fresh"].as_object().unwrap();
        assert_eq!(fresh.len(), if name.ends_with("_case") { 1 } else { 2 });
        assert!(
            fresh
                .values()
                .all(|reason| reason == "Fresh assessment requested."),
            "{record}"
        );
    }
    fs::write(
        fixture.project.join("evidence/requirements.alpha.json"),
        "{invalid",
    )
    .unwrap();
    let repaired = fixture.run(&["author", "--all"]);
    assert!(repaired.status.success(), "{repaired:?}");
    assert!(String::from_utf8_lossy(&repaired.stderr).contains("invalid evidence"));
    assert_eq!(server.subjects().len(), 15);
    assert_eq!(
        fixture.evidence("requirements.alpha")["determination"],
        true
    );

    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    fs::write(&fixture.config, &fixture.config_text).unwrap();
    let before = fixture.evidence("requirements.alpha_case");
    let requests_before = server.subjects().len();
    let output = fixture.run(&["author", "requirements.alpha_case", "--stdout"]);
    assert!(output.status.success(), "{output:?}");
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        printed["review_context"]["fresh"]["review"],
        "Fresh assessment requested."
    );
    assert_eq!(printed["example"], before["example"]);
    assert_eq!(server.subjects().len(), requests_before + 1);
    assert_eq!(fixture.evidence("requirements.alpha_case"), before);
}

// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.submission.stdout`
#[test]
// {test}`requirements.authoring.assessment_kind.fixme`
fn force_and_stdout_use_fresh_tasks_for_stale_true_and_fixme_records() {
    for stale in [false, true] {
        for fixme in [false, true] {
            for flag in ["--force", "--stdout"] {
                let server = Server::start(false, None);
                let fixture = Fixture::new(&server.endpoint, None);
                let source = fixture.project.join("src/lib.rs");
                let text = fs::read_to_string(&source).unwrap();
                fs::write(&source, format!("{text}\n// {{test}}`requirements.alpha`\n#[test]\nfn alpha_requirement() {{ assert_eq!(alpha(), 1); }}\n// :::{{fixme}} requirements.alpha\n// Additional boundary coverage.\n// :::\nfn gap() {{}}\n")).unwrap();
                assert!(
                    fixture
                        .run(&["author", "requirements.alpha"])
                        .status
                        .success()
                );
                let path = fixture.project.join("evidence/requirements.alpha.json");
                if fixme {
                    let mut record = fixture.evidence("requirements.alpha");
                    record["determination"] = json!({"FIXME":["Additional boundary coverage."]});
                    record["criteria"]["behavioral"]["output"] = json!({"status":"acknowledged_gap","entries":["Additional boundary coverage."],"rationale":"Fixture acknowledged gap."});
                    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
                }
                let before = fs::read(&path).unwrap();
                if stale {
                    fs::write(
                        &source,
                        fs::read_to_string(&source).unwrap().replace(
                            "fn alpha_requirement() { assert_eq!(alpha(), 1); }",
                            "fn alpha_requirement() { assert_eq!(alpha(), 1_u8); }",
                        ),
                    )
                    .unwrap();
                }
                let output = fixture.run(&["author", "requirements.alpha", flag]);
                assert!(output.status.success(), "{output:?}");
                let record = if flag == "--stdout" {
                    assert_eq!(fs::read(&path).unwrap(), before);
                    serde_json::from_slice::<Value>(&output.stdout).unwrap()
                } else {
                    fixture.evidence("requirements.alpha")
                };
                for criterion in ["structural", "behavioral"] {
                    assert_eq!(
                        record["review_context"]["fresh"][criterion], "Fresh assessment requested.",
                        "{record}"
                    );
                }
                let state = server.requests.0.lock().unwrap();
                assert_eq!(state.structural_requests.len(), 2);
                assert_eq!(state.conversations.len(), 2);
                for request in [&state.structural_requests[1], &state.conversations[1].1] {
                    let system = request["messages"][0]["content"].as_str().unwrap();
                    assert!(system.contains("Form an independent judgment"), "{system}");
                    assert!(!system.contains("Trust the previous judgment"), "{system}");
                }
            }
        }
    }
}

// {test}`requirements.authoring.assessment_kind.invalid_evidence`
#[test]
fn unreadable_subject_evidence_is_reported_in_named_and_batch_authoring() {
    let server = Server::start(false, None);
    let fixture = Fixture::new(&server.endpoint, None);
    let path = fixture.project.join("evidence/requirements.alpha.json");
    fs::create_dir_all(&path).unwrap();
    for selection in ["requirements.alpha", "--all"] {
        let output = fixture.run(&["author", selection, "--stale"]);
        let report = String::from_utf8_lossy(&output.stderr);
        assert!(
            report.contains("requirements.alpha.json")
                && report.to_lowercase().contains("directory"),
            "{report}"
        );
        assert!(path.is_dir());
    }
}

// {test}`requirements.authoring.refresh.reporting`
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
    paths: Arc<Mutex<Vec<String>>>,
    headers: Arc<Mutex<Vec<String>>>,
}

impl FakeGithub {
    // {test}`requirements.authoring.github_reads`
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new("open"));
        let requests = Arc::new(Mutex::new(0));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let served_paths = paths.clone();
        let headers = Arc::new(Mutex::new(Vec::new()));
        let served_headers = headers.clone();
        let (served_state, served) = (state.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                served_paths
                    .lock()
                    .unwrap()
                    .push(request.trim_end().to_owned());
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
            paths,
            headers,
        }
    }

    // {cite}`habeas:util`
    fn requests(&self) -> usize {
        *self.requests.lock().unwrap()
    }
}

// {test}`requirements.authoring.github_reads.acknowledgments`
// {test}`requirements.authoring.fixme_inputs`
// {test}`requirements.authoring.github_reads`
#[test]
fn initial_acknowledgments_supply_closed_and_missing_issue_states_without_source() {
    for issue_state in ["closed", "open"] {
        let server = Server::start(false, None);
        let github = FakeGithub::start();
        *github.state.lock().unwrap() = issue_state;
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
            let expected_state = if issue.ends_with("#404") {
                "closed"
            } else {
                issue_state
            };
            let expected =
                format!("\"reference\": \"{issue}\",\n        \"state\": \"{expected_state}\"");
            assert!(user.contains(&expected), "{user}");
        }
        let paths = github.paths.lock().unwrap();
        for issue in [125, 404] {
            assert!(
                paths.contains(&format!("GET /repos/example/queue/issues/{issue} HTTP/1.1")),
                "{paths:?}"
            );
        }
        assert!(user.contains("Boundary cases are untested."), "{user}");
        assert!(!user.contains("pub fn beta()"), "{user}");
    }
}

// {test}`requirements.authoring.github_reads.acknowledgments`
// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.stale_reassessment.retention`
// {test}`requirements.authoring.github_reads.cache`
// {test}`requirements.authoring.persistence.precedent`
// {test}`requirements.authoring.stale_inputs.roles`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.assessment_kind.fixme`
// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.authoring.stale_inputs`
// {test}`requirements.cli.status`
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
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, format!("{text}\n// :::{{fixme}} requirements.beta\n// Second acknowledged gap.\n// :::\nfn another_gap() {{}}\n")).unwrap();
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
    beta["determination"] = json!({"FIXME": ["example/queue#125", "Second acknowledged gap."]});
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
    let initial_github_reads = github.requests();
    let status = run(&["status", "--verbose"]);
    assert_eq!(github.requests(), initial_github_reads);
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
    assert_eq!(
        previous_reason,
        "Fixture judgment for requirement requirements.beta; src/lib.rs supplies the implementation and test inputs."
    );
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
    assert_eq!(open_payload["previous_judgment"], beta["determination"]);
    assert!(open_system.contains("A {fixme} describing a gap that your review establishes\n  no longer exists within its task's scope is itself a gap."));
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
    assert!(!run(&["status", "--verbose"]).contains("stale"));
    assert_eq!(github.requests(), reads);
    fs::remove_file(&cache).unwrap();
    let status = run(&["status", "--verbose"]);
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
        json!({"FIXME":["example/queue#125", "Second acknowledged gap."]})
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
    assert_eq!(
        beta["review_context"]["decisions"]["behavioral"]["rationale"],
        "Fix the missing check. — Fixture judgment for requirement requirements.beta; src/lib.rs supplies the implementation and test inputs."
    );
    let messages = &request["messages"];
    assert_eq!(
        messages
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["system", "user"]
    );
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("Use only manual corrections")
    );
    assert!(messages[0]["content"].as_str().unwrap().contains(
        "Revisit the recorded acknowledged gaps and the validity of each acknowledgment"
    ));
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("a {fixme} naming a\n  closed issue no longer acknowledges its gap.")
    );
    let subject = messages[1]["content"].as_str().unwrap();
    let payload: Value = common::precedent(&subject);
    assert_eq!(
        payload["previous_judgment"],
        json!({"FIXME":["example/queue#125", "Second acknowledged gap."]})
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
    for context in [&open_payload, &payload] {
        let acknowledgments = context["acknowledgments"].as_array().unwrap();
        assert!(
            acknowledgments.iter().any(|ack| ack["body"]
                .to_string()
                .contains("Zero capacity is untested")),
            "{context}"
        );
        assert!(
            acknowledgments.iter().any(|ack| ack["file"] == "src/lib.rs"
                && ack["item"] == "fn[another_gap]"
                && ack["body"].to_string().contains("Second acknowledged gap.")
                && ack["issues"] == json!([])),
            "{context}"
        );
        let inputs = context["mandatory_inputs"].as_array().unwrap();
        let declaration = inputs
            .iter()
            .find(|input| input["data"]["Requirement"] == "requirements.beta")
            .unwrap_or_else(|| panic!("{inputs:?}"));
        assert!(!declaration["node"].is_null());
    }
    for text in [
        open_request["messages"][1]["content"].as_str().unwrap(),
        subject,
    ] {
        assert!(
            text.contains("Preserve the zero-capacity check.")
                && text.contains("beta MUST return two."),
            "{text}"
        );
    }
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

// {test}`requirements.authoring.github_reads.acknowledgments`
// {test}`requirements.authoring.github_reads.cache`
// {test}`requirements.cli.status`
// {test}`requirements.cli.fixme_issues`
#[test]
fn compact_status_counts_and_lists_closed_and_missing_fixme_issues_as_stale() {
    for (issue, preceding_open) in [
        ("example/queue#125", false),
        ("example/queue#404", false),
        ("example/queue#404", true),
    ] {
        let server = Server::start(false, None);
        let github = FakeGithub::start();
        *github.state.lock().unwrap() = if preceding_open { "open" } else { "closed" };
        let fixture = Fixture::new(&server.endpoint, None);
        let source = fixture.project.join("src/lib.rs");
        let first_issue = if preceding_open {
            "// :github: example/queue#125\n"
        } else {
            ""
        };
        fs::write(&source, fs::read_to_string(&source).unwrap().replace(
            "pub fn beta()",
            &format!("// :::{{fixme}} requirements.beta\n{first_issue}// :github: {issue}\n// Missing a boundary test.\n// :::\npub fn beta()")
        )).unwrap();
        assert!(fixture.run(&["author", "--all"]).status.success());
        let mut beta = fixture.evidence("requirements.beta");
        beta["determination"] = json!({"FIXME": [issue]});
        beta["criteria"]["behavioral"]["output"] = json!({"status":"acknowledged_gap", "entries":[issue], "rationale":"Acknowledged test gap."});
        fs::write(
            fixture.project.join("evidence/requirements.beta.json"),
            beta.to_string(),
        )
        .unwrap();
        let _validation = fixture
            .command()
            .env("HABEAS_GITHUB_API_URL", &github.endpoint)
            .arg("validate")
            .output()
            .unwrap();
        assert_eq!(
            github.requests(),
            0,
            "repository validation stays offline with a cold cache"
        );
        for flags in [vec![], vec!["--stale"], vec!["--false"], vec!["--missing"]] {
            let output = fixture
                .command()
                .env("HABEAS_GITHUB_API_URL", &github.endpoint)
                .arg("status")
                .args(&flags)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let status = String::from_utf8(output.stdout).unwrap();
            if flags.is_empty() {
                assert!(status.contains("* 1 evidence files are stale"), "{status}");
                assert!(status.contains("* 0 evidence files are false"), "{status}");
                assert!(
                    status.contains("* 0 evidence files are missing"),
                    "{status}"
                );
            } else if flags == ["--stale"] {
                assert_eq!(
                    status,
                    "* `evidence/requirements.beta.json`: stale: other\n"
                );
            } else {
                assert_eq!(status, "", "{flags:?}");
            }
        }
        if preceding_open {
            assert_eq!(github.requests(), 2, "both option lines are looked up");
            let output = fixture
                .command()
                .env("HABEAS_GITHUB_API_URL", &github.endpoint)
                .args(["status", "--verbose"])
                .output()
                .unwrap();
            assert!(output.status.success());
            let details = String::from_utf8(output.stdout).unwrap();
            assert!(
                details.contains(
                    "src/lib.rs:5: {fixme} names example/queue#404, which does not exist"
                ),
                "{details}"
            );
            assert!(
                details.contains(
                    "src/lib.rs:10: fn beta fails: its {fixme} at line 5 names example/queue#404"
                ),
                "{details}"
            );
        }
        assert_eq!(server.subjects().len(), 6, "status never assesses records");
    }
}

// {test}`requirements.cli.status`
// {test}`requirements.cli.fixme_issues`
#[test]
fn status_reports_an_unnamed_declaration_fixme_and_its_containing_requirement() {
    for issue in ["example/queue#125", "example/queue#404"] {
        let server = Server::start(false, None);
        let github = FakeGithub::start();
        *github.state.lock().unwrap() = "closed";
        let fixture = Fixture::new(&server.endpoint, None);
        let chapter = fixture.project.join("md/requirements.md");
        let text = fs::read_to_string(&chapter).unwrap().replace(
            ":::{req} beta\nbeta MUST return two.\n:::",
            &format!("::::{{req}} beta\nbeta MUST return two.\n:::{{fixme}}\n:github: {issue}\nMissing a boundary test.\n:::\n::::"));
        let requirement_line = text
            .lines()
            .position(|line| line == "::::{req} beta")
            .unwrap()
            + 1;
        let fixme_line = text.lines().position(|line| line == ":::{fixme}").unwrap() + 1;
        fs::write(chapter, text).unwrap();
        assert!(fixture.run(&["author", "--all"]).status.success());
        let output = fixture
            .command()
            .env("HABEAS_GITHUB_API_URL", &github.endpoint)
            .args(["status", "--verbose"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let details = String::from_utf8(output.stdout).unwrap();
        let state = if issue.ends_with("#125") {
            "is closed"
        } else {
            "does not exist"
        };
        assert!(
            details.contains(&format!(
                "md/requirements.md:{fixme_line}: {{fixme}} names {issue}, which {state}"
            )),
            "{details}"
        );
        assert!(details.contains(&format!("md/requirements.md:{requirement_line}: requirement requirements.beta fails: its {{fixme}} at line {fixme_line} names {issue}, which {state}")), "{details}");
        assert_eq!(github.requests(), 1);
    }
}

// {test}`requirements.authoring.github_reads.cache`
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
        let status = run(&["status", "--verbose"]);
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

// {test}`requirements.authoring.assessment_kind.fixme`
// {test}`requirements.authoring.reassessment.assessment_kind`
// {test}`requirements.authoring.reassessment.iteration`
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.batch`
// {test}`requirements.authoring.submission`
#[test]
// {test}`requirements.authoring.reassessment`
fn reference_edits_reassess_a_skipped_subject_sharing_the_changed_input() {
    for prior in ["true", "false", "FIXME"] {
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
            if prior == "FIXME" {
                "// {test}`requirements.beta`\n#[test]\nfn shared() {\n// :::{fixme} requirements.beta\n// :github: example/queue#125\n// Known gap.\n// :::\n}\n"
            } else {
                "// {test}`requirements.beta`\n#[test]\nfn shared() {}\n"
            },
        )
        .unwrap();
        fs::write(
            &fixture.config,
            fixture
                .config_text
                .replace("policy = 'once'", "policy = 'confirm'"),
        )
        .unwrap();
        let first = fixture.run(&["author", "requirements.beta", "--policy", "once"]);
        assert!(first.status.success(), "{first:?}");
        let site = fixture.run(&["author", "sites:requirements.beta", "--policy", "once"]);
        assert!(site.status.success(), "{site:?}");
        let site_path = fixture
            .project
            .join("evidence/sites/requirements.beta/src/lib.rs/fn[shared].json");
        let mut previous: Value = serde_json::from_slice(&fs::read(&site_path).unwrap()).unwrap();
        previous["determination"] = match prior {
            "false" => json!(false),
            "FIXME" => json!({"FIXME":["example/queue#125"]}),
            _ => json!(true),
        };
        previous["rationale"] = json!(format!("Immediately preceding {prior} reasoning."));
        fs::write(&site_path, previous.to_string()).unwrap();
        let output = fixture.run(&[
            "author",
            "requirements.alpha",
            "--force",
            "--policy",
            "once",
        ]);
        assert!(output.status.success(), "{output:?}");
        let seen = server.subjects();
        assert_eq!(seen.len(), 6, "{prior}: {seen:?} {output:?}");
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
            let prior_true = name == "src/lib.rs fn[shared]" && prior != "false";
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
            let system = messages[0]["content"].as_str().unwrap();
            let subject = messages[1]["content"].as_str().unwrap();
            assert!(subject.contains("requirements.alpha") && subject.contains("fn shared()"));
            assert!(
                subject.contains("// {test}`requirements.alpha`"),
                "{subject}"
            );
            if prior_true {
                let context = common::precedent(subject);
                assert_eq!(context["previous_judgment"], previous["determination"]);
                assert_eq!(context["previous_rationale"], previous["rationale"]);
                assert!(system.contains(
                    "For a previous FIXME judgment: Revisit the recorded acknowledged gaps"
                ));
            } else {
                assert!(system.contains("Form an independent judgment"));
            }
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
        assert_eq!(fixture.usage().len(), 5);
        assert!(fixture.usage().iter().all(|run| run["policy"] == "once"));
    }
}

// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.concurrency.execution`
// {test}`requirements.authoring.corrections.apply.preservation`
// {test}`requirements.authoring.corrections.apply.selection`
// {test}`requirements.authoring.reassessment.assessment_kind`
// {test}`requirements.authoring.reassessment.iteration`
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.submission`
#[test]
// {test}`requirements.authoring.corrections.apply`
// {test}`requirements.authoring.progress`
// {test}`requirements.authoring.reassessment`
fn batch_collects_all_shared_file_findings_before_editing() {
    let server = Server::start_with(false, Behavior::RepairSharedReferences);
    let fixture = Fixture::new(&server.endpoint, Some(2));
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    for name in ["alpha", "beta", "delta", "gamma"] {
        assert!(
            stderr.contains(&format!(
                "requirements.{name}: Add `{{test}}` to `src/lib.rs#fn[shared]` (applied)"
            )),
            "{stderr}"
        );
    }
    let edited = fs::read_to_string(source).unwrap();
    let markers = ["alpha", "beta", "delta", "gamma"]
        .map(|name| format!("// {{test}}`requirements.{name}`\n"))
        .concat();
    assert_eq!(edited, format!("{markers}{original}"));
    let state = server.requests.0.lock().unwrap();
    assert_eq!(state.peak, 2);
    assert_eq!(state.assessment_peak, 2);
    assert!(state.assessments.is_empty());
    let (initial, retries) = state.source_snapshots.split_at(subjects.len() * 2);
    assert!(initial.iter().all(|(_, text)| text == original));
    assert_eq!(retries.len(), subjects.len());
    // Every request following the source edit is a separate reassessment.
    // Count simultaneous requests in this round independently of the first round.
    let round = &state.timeline[initial.len()..];
    let peak = round
        .iter()
        .map(|(_, start, _)| {
            round
                .iter()
                .filter(|(_, arrived, answered)| arrived <= start && answered.unwrap() > *start)
                .count()
        })
        .max();
    assert_eq!(
        peak,
        Some(2),
        "four peers reassessed with concurrency two: {round:?}"
    );
    for name in subjects {
        let label = format!("requirement requirements.{name}");
        let request = &state
            .conversations
            .iter()
            .rev()
            .find(|(subject, _)| subject == &label)
            .unwrap()
            .1;
        let message = request["messages"][1]["content"].as_str().unwrap();
        assert!(
            message.contains("fn shared() {}")
                && message.contains(&format!("{{test}}`requirements.{name}`")),
            "{message}"
        );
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

// {test}`requirements.authoring.reassessment.paused`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.reassessment.iteration`
// {test}`requirements.authoring.refresh`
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
        assert!(
            stderr.contains("requirements.beta: Add `{test}` to `src/lib.rs#fn[shared]` (applied)"),
            "{stderr}"
        );
        if unreachable {
            let line = stderr
                .lines()
                .find(|line| {
                    line.starts_with("requirements.alpha: paused with unapplied correction:")
                })
                .unwrap();
            assert!(
                line.contains("fn[removed]") && line.contains("no outline node matches"),
                "{line}"
            );
        } else {
            assert!(
                stderr.contains(
                    "requirements.alpha: paused for manual work: Assert the missing boundary."
                ),
                "{stderr}"
            );
        }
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

// {test}`requirements.references.citation_review`
// {test}`requirements.authoring.reassessment.iteration`
// {test}`requirements.authoring.refresh`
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

// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.refresh.filtered_preservation`
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.batch`
#[test]
fn standalone_category_filters_assess_only_the_selected_union() {
    for flags in [
        vec!["--stale"],
        vec!["--missing"],
        vec!["--stale", "--missing"],
        vec!["--all", "--stale"],
        vec!["--all", "--missing"],
        vec!["--all", "--stale", "--missing"],
    ] {
        let server = Server::start(false, None);
        let fixture = Fixture::new(&server.endpoint, None);
        assert!(fixture.run(&["author", "--all"]).status.success());
        let current_before = fixture.evidence("requirements.delta");
        let stale_path = fixture.project.join("evidence/requirements.alpha.json");
        let stale_before = fs::read_to_string(&stale_path).unwrap();
        let source = fixture.project.join("src/lib.rs");
        fs::write(
            &source,
            fs::read_to_string(&source)
                .unwrap()
                .replace("-> u8 { 1 }", "-> u8 { 1_u8 }"),
        )
        .unwrap();
        let missing_path = fixture.project.join("evidence/requirements.beta.json");
        fs::remove_file(&missing_path).unwrap();
        let false_path = fixture.project.join("evidence/requirements.gamma.json");
        let record = fixture.evidence("requirements.gamma");
        let failed = json!({
            "requirement": record["requirement"],
            "determination": false,
            "rationale": "The criterion is not satisfied.",
            "references": record["references"],
            "inputs": record["inputs"],
        })
        .to_string();
        fs::write(&false_path, &failed).unwrap();
        let orphan = fixture
            .project
            .join("evidence/citations/removed.rs/fn[gone].json");
        fs::create_dir_all(orphan.parent().unwrap()).unwrap();
        fs::write(&orphan, "orphaned review").unwrap();
        let orphan_site = fixture
            .project
            .join("evidence/sites/requirements.gone/removed.rs/fn[gone].json");
        fs::create_dir_all(orphan_site.parent().unwrap()).unwrap();
        fs::write(&orphan_site, "orphaned site review").unwrap();
        let orphan_requirement = fixture.project.join("evidence/requirements.removed.json");
        fs::write(&orphan_requirement, "orphaned requirement review").unwrap();
        let structural_before = server.requests.0.lock().unwrap().structural_requests.len();
        let mut args = vec!["author"];
        args.extend_from_slice(&flags);
        let output = fixture.run(&args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("4 skipped as current"),
            "{output:?}"
        );
        assert_eq!(fixture.evidence("requirements.delta"), current_before);
        let subjects = server.subjects();
        let mut selected = subjects[6..].to_vec();
        selected.sort();
        let mut expected = vec![];

        if flags.contains(&"--missing") {
            expected.push("requirement requirements.beta");
        }
        assert_eq!(selected, expected, "{args:?}");
        // An implementation edit now reassesses only the structural criterion.
        assert_eq!(
            server.requests.0.lock().unwrap().structural_requests.len() - structural_before,
            usize::from(flags.contains(&"--stale")) + usize::from(flags.contains(&"--missing")),
            "{args:?}"
        );
        assert_eq!(fs::read_to_string(false_path).unwrap(), failed);
        if !flags.contains(&"--stale") {
            assert_eq!(fs::read_to_string(stale_path).unwrap(), stale_before);
        }
        assert_eq!(missing_path.exists(), flags.contains(&"--missing"));
        assert_eq!(
            fs::read_to_string(orphan_requirement).unwrap(),
            "orphaned requirement review"
        );
        assert_eq!(fs::read_to_string(orphan).unwrap(), "orphaned review");
        assert_eq!(
            fs::read_to_string(orphan_site).unwrap(),
            "orphaned site review"
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Deleted orphaned review"));
    }
}

// {test}`requirements.authoring.refresh.current`
// {test}`requirements.authoring.refresh.filtered_preservation`
// {test}`requirements.authoring.refresh`
// {test}`requirements.references.citation_review`
// {test}`requirements.references.site_review`
// {test}`requirements.cli.status`
#[test]
fn category_filters_select_missing_and_stale_citation_and_site_reviews() {
    let citation = (
        "citations:src/lib.rs#fn[helper]",
        "evidence/citations/src/lib.rs/fn[helper].json",
    );
    let site = (
        "sites:requirements.spread/src/lib.rs#fn[alpha]",
        "evidence/sites/requirements.spread/src/lib.rs/fn[alpha].json",
    );
    for (missing, stale) in [(citation, site), (site, citation)] {
        let server = Server::start(false, None);
        let fixture = Fixture::new(&server.endpoint, None);
        let chapter = fixture.project.join("md/requirements.md");
        fs::write(&chapter, format!("{}\n:::::{{req}} spread\nEach public function MUST return a constant.\n\n::::{{sites}} public\n```yaml\nlanguage: rust\nrule: {{ kind: function_item, regex: \"^pub fn alpha\" }}\nmatch: [\"pub fn alpha() {{}}\"]\nno_match: [\"fn alpha() {{}}\"]\n```\n::::\n:::::\n", fs::read_to_string(&chapter).unwrap())).unwrap();
        let source = fixture.project.join("src/lib.rs");
        fs::write(
            &source,
            format!(
                "{}\n// {{cite}}`requirements.alpha`\nfn helper() {{}}\n",
                fs::read_to_string(&source).unwrap()
            ),
        )
        .unwrap();
        let output = fixture.run(&["author", "--all"]);
        assert!(output.status.success(), "{output:?}");
        let count = server.subjects().len();
        let missing_path = fixture.project.join(missing.1);
        let stale_path = fixture.project.join(stale.1);
        let status = |flags: &[&str]| {
            let mut args = vec!["status"];
            args.extend_from_slice(flags);
            let output = fixture.run(&args);
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(status(&["--false", "--stale", "--missing"]), "");
        let current = status(&[]);
        for category in ["false", "stale", "missing"] {
            assert!(
                current.contains(&format!("* 0 evidence files are {category}")),
                "{current}"
            );
        }
        let originals = [
            fs::read(&missing_path).unwrap(),
            fs::read(&stale_path).unwrap(),
        ];
        for (path, original) in [(&missing_path, &originals[0]), (&stale_path, &originals[1])] {
            let mut record: Value = serde_json::from_slice(original).unwrap();
            record["determination"] = json!(false);
            fs::write(path, record.to_string()).unwrap();
        }
        // With no selection, both false review paths must appear in sorted order.
        let mut false_lines = [
            format!("* `{}`: false", missing.1),
            format!("* `{}`: false", stale.1),
        ];
        false_lines.sort();
        assert_eq!(
            status(&["--false"]),
            format!("{}\n", false_lines.join("\n"))
        );
        assert_eq!(
            status(&["--false", "--stale", "--missing"]),
            format!("{}\n", false_lines.join("\n"))
        );
        assert!(status(&[]).contains("* 2 evidence files are false"));
        assert_eq!(status(&["--stale", "--missing"]), "");
        for (path, original) in [(&missing_path, &originals[0]), (&stale_path, &originals[1])] {
            fs::write(path, original).unwrap();
        }
        fs::remove_file(&missing_path).unwrap();
        fs::write(&stale_path, "{invalid").unwrap();
        let missing_line = format!("* `{}`: missing\n", missing.1);
        let stale_line = format!("* `{}`: stale: other\n", stale.1);
        assert_eq!(status(&["--missing"]), missing_line);
        assert_eq!(status(&["--stale"]), stale_line);
        assert_eq!(status(&["--false"]), "");
        let mut union = [missing_line.trim_end(), stale_line.trim_end()];
        union.sort();
        assert_eq!(
            status(&["--false", "--stale", "--missing"]),
            format!("{}\n", union.join("\n"))
        );
        let summary = status(&[]);
        for category in ["stale", "missing"] {
            assert!(
                summary.contains(&format!("* 1 evidence files are {category}")),
                "{summary}"
            );
        }
        for (selection, path) in [
            ("requirements.alpha", citation.1),
            ("requirements.spread", site.1),
        ] {
            let expected = if path == missing.1 {
                &missing_line
            } else {
                &stale_line
            };
            assert_eq!(
                &status(&[selection, "--false", "--stale", "--missing"]),
                expected
            );
        }
        for args in [
            ["author", stale.0, "--missing"],
            ["author", missing.0, "--stale"],
        ] {
            let output = fixture.run(&args);
            assert!(output.status.success(), "{args:?}: {output:?}");
        }
        assert_eq!(server.subjects().len(), count);
        let output = fixture.run(&["author", "--missing"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(server.subjects().len(), count + 1);
        assert!(missing_path.exists());
        assert_eq!(fs::read_to_string(&stale_path).unwrap(), "{invalid");
        let output = fixture.run(&["author", stale.0, "--stale"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(server.subjects().len(), count + 2);
        fs::remove_file(&missing_path).unwrap();
        fs::write(&stale_path, "{invalid").unwrap();
        let output = fixture.run(&["author", "--stale", "--missing"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(server.subjects().len(), count + 4);
        for path in [&missing_path, &stale_path] {
            let record: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(record["determination"], true);
        }
    }
}

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.reporting.stability`
// {test}`requirements.authoring.batch.outcomes`
// {test}`requirements.authoring.persistence.outcomes`
#[test]
// {test}`requirements.authoring.reporting.verbose`
fn completed_false_results_preserve_all_records_and_exit_successfully_in_both_verbosity_modes() {
    for verbose in [false, true] {
        let server = Server::start_with(false, Behavior::FalseOnly);
        let fixture = Fixture::new(&server.endpoint, Some(2));
        let mut args = vec!["author", "--all"];
        if verbose {
            args.push("--verbose");
        }
        let output = fixture.run(&args);
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("6 authored; 0 skipped as current; 0 failed")
        );
        for name in [
            "alpha",
            "beta",
            "gamma",
            "delta",
            "alpha_case",
            "gamma_case",
        ] {
            assert_eq!(
                fixture.evidence(&format!("requirements.{name}"))["determination"],
                !matches!(name, "alpha" | "beta")
            );
        }
        for name in ["alpha", "beta"] {
            let record = fixture.evidence(&format!("requirements.{name}"));
            assert_eq!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(record["rationale"].as_str().unwrap()),
                verbose
            );
        }
        let errors = habeas::validate_repository(&fixture.project)
            .unwrap()
            .errors;
        assert!(errors.iter().any(|e| e.starts_with("evidence/requirements.alpha.json: determination is false:")), "{errors:?}");
    }
}

// {test}`requirements.authoring.refresh.reporting`
// {test}`requirements.authoring.progress.terminal`
// {test}`requirements.authoring.reporting`
#[cfg(unix)]
#[test]
fn dumb_terminal_preserves_mixed_outcomes_and_summary_without_controls() {
    let server = Server::start_with(false, Behavior::MixedJudgments);
    let fixture = Fixture::new(&server.endpoint, Some(2));
    let output = fixture.run_in_pty(false, "dumb");
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(!text.contains('\x1b'));
    assert!(!text.replace("\r\n", "\n").contains('\r'));
    for expected in [
        "requirements.alpha: false",
        "requirements.beta: FIXME",
        "fixture model rejected",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("5 authored; 0 skipped as current; 1 failed")
    );
}

// {test}`requirements.authoring.github_reads.cache`
// {test}`requirements.authoring.github_reads.acknowledgments`
#[test]
fn source_acknowledgments_and_github_tools_share_the_state_root_cache() {
    for (issue_state, offline) in [("closed", false), ("open", false), ("open", true)] {
        let server = Server::start_with(
            false,
            if offline {
                Behavior::Judgments {
                    failing_subject: None,
                }
            } else {
                Behavior::ReadGithubTwice
            },
        );
        let github = FakeGithub::start();
        *github.state.lock().unwrap() = issue_state;
        let fixture = Fixture::new(&server.endpoint, None);
        let path = fixture.project.join("src/lib.rs");
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, original.replace("pub fn beta()", "// :::{fixme} requirements.beta\n// :github: example/queue#125\n// :github: example/queue#404\n// A boundary assertion is missing.\n// :::\npub fn beta()")).unwrap();
        let output = fixture
            .command()
            .env(
                "HABEAS_GITHUB_API_URL",
                if offline {
                    "http://127.0.0.1:9"
                } else {
                    &github.endpoint
                },
            )
            .args(["author", "requirements.beta"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            github.requests(),
            if offline { 0 } else { 2 },
            "two acknowledgment lookups, with both tool reads reusing the cache"
        );
        let cache = fixture.state.join(if cfg!(windows) {
            "habeas/state/github/example+queue+125.json"
        } else {
            "habeas/github/example+queue+125.json"
        });
        assert_eq!(cache.is_file(), !offline);
        let requests = server.requests.0.lock().unwrap();
        assert_eq!(requests.conversations.len(), if offline { 1 } else { 3 });
        for (_, request) in &requests.conversations[1..] {
            let messages = request["messages"].as_array().unwrap();
            let tool = messages
                .iter()
                .rev()
                .find(|message| message["role"] == "tool")
                .unwrap();
            let content: Value = serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
            assert_eq!(content["state"], issue_state);
            assert_eq!(content["reference"], "example/queue#125");
        }
        let structural = requests.structural_requests.first().unwrap();
        let message = structural["messages"][1]["content"].as_str().unwrap();
        let json_text = message.split_once("# Mandatory inputs\n\n").unwrap().1;
        let inputs: Value = serde_json::Deserializer::from_str(json_text)
            .into_iter()
            .next()
            .unwrap()
            .unwrap();
        let input = inputs
            .as_array()
            .unwrap()
            .iter()
            .find(|input| {
                input["data"]["Source"]["resource"]["location"] == "src/lib.rs"
                    && input["data"]["Source"]["selector"] == "fn[beta]"
            })
            .unwrap_or_else(|| panic!("{inputs}"));
        assert_eq!(
            input["github_issues"],
            json!([{"issue":"example/queue#125","state":if offline { "open" } else { issue_state }},{"issue":"example/queue#404","state":if offline { "open" } else { "closed" }}])
        );
        assert!(
            fixture.evidence("requirements.beta")["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|input| input.get("github_issues").is_none())
        );
    }
}
