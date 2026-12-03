mod common;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const SUBJECT: &str = "requirements.ready";
const REQUIREMENT: &str = "SECRET_REQUIREMENT_TEXT MUST implement {term}`terms.readiness`.";
const MODEL: &str = "fixture:q4_K_M";
const AUTH: &str = "SECRET_AUTH_VALUE";

// {cite}`habeas:util`
struct Request {
    headers: String,
    body: Value,
}

/// A request's system prompt and subject message, as Ollama's leading
/// `system` and `user` messages, Bedrock's `system` blocks and first
/// message, or OpenAI's instructions and input message.
// {cite}`habeas:util`
fn opening(body: &Value) -> (String, String) {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    if body.get("system").is_some() {
        (
            text(&body["system"][0]["text"]),
            text(&body["messages"][0]["content"][0]["text"]),
        )
    } else if body.get("input").is_some() {
        assert_eq!(body["input"][0]["role"], "user");
        (
            text(&body["instructions"]),
            text(&body["input"][0]["content"][0]["text"]),
        )
    } else {
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        (
            text(&body["messages"][0]["content"]),
            text(&body["messages"][1]["content"]),
        )
    }
}

/// A request's system prompt and subject message joined, for checks that
/// text reaches the model in either.
// {cite}`habeas:util`
fn prompt_text(body: &Value) -> String {
    let (system, subject) = opening(body);
    format!("{system}\n\n{subject}")
}

// {cite}`habeas:util`
struct Server {
    endpoint: String,
    thread: JoinHandle<Vec<Request>>,
}

impl Server {
    /// Script structural turns, then a successful behavioral verdict for each completed review.
    fn structural(turns: Vec<Value>) -> Self {
        let mut responses = Vec::new();
        for turn in turns {
            let submitted = turn
                .pointer("/message/tool_calls/0/function/name")
                .is_some_and(|name| name == "submit_result");
            responses.push(turn);
            if submitted {
                responses.push(successful_review());
            }
        }
        Self::script(responses, true, || {})
    }
    // {cite}`habeas:util`
    fn start(responses: Vec<Value>) -> Self {
        Self::start_with(responses, || {})
    }

    // {test}`requirements.authoring.persistence`
    fn start_with(responses: Vec<Value>, before_reply: impl FnMut() + Send + 'static) -> Self {
        Self::script(responses, false, before_reply)
    }
    fn script(
        responses: Vec<Value>,
        both: bool,
        mut before_reply: impl FnMut() + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let thread = thread::spawn(move || {
            let mut requests = Vec::new();
            let mut responses = responses.into_iter().peekable();
            while responses.peek().is_some() {
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "model did not send the expected request"
                            );
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("cannot accept mock request: {error}"),
                    }
                };
                // Accepted sockets can inherit the listener's nonblocking mode
                // (macOS). Wait for request bytes using the read timeout below.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line);
                }
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .expect("request has content length");
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                // These transport scripts drive the behavioral review. Answer its independent structural peer separately.
                if !both && ["Assess whether implementation roots support the requirement's stated structural obligations.", "Reassess structural properties"].iter().any(|prefix| request.to_string().contains(prefix)) {
                    let args = json!({"result":{"status":"success","rationale":"Structural review complete."}});
                    let response = if request.get("system").is_some() {
                        json!({"output":{"message":{"role":"assistant","content":[{"toolUse":{"toolUseId":"structure","name":"submit_result","input":args}}]}},"stopReason":"tool_use","usage":{"inputTokens":0,"outputTokens":0,"totalTokens":0},"metrics":{"latencyMs":1}})
                    } else if request.get("input").is_some() {
                        json!({"id":"resp_structure","object":"response","status":"completed","model":"fixture","output":[{"type":"function_call","id":"fc_structure","call_id":"structure","name":"submit_result","arguments":args.to_string(),"status":"completed"}],"usage":{"input_tokens":0,"output_tokens":0,"total_tokens":0}})
                    } else { let mut reply = reply(vec![call("structure", "submit_result", args)]); reply["prompt_eval_count"]=json!(0); reply["eval_count"]=json!(0); reply };
                    let body = response.to_string();
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                    continue;
                }
                let response = responses.next().unwrap();
                requests.push(Request {
                    headers,
                    body: request,
                });
                before_reply();
                let mut response = response;
                if response == json!({"__next_page":true}) {
                    let messages = requests.last().unwrap().body["messages"]
                        .as_array()
                        .unwrap();
                    let page: Value =
                        serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap())
                            .unwrap();
                    let uuid = page["next"]
                        .as_str()
                        .expect("requested a paged tool result");
                    response = reply(vec![call("next", "get_next_page", json!({"uuid":uuid}))]);
                }
                if response == json!({"__read_edge_target":true}) {
                    let body = &requests.last().unwrap().body;
                    let result: Value = serde_json::from_str(
                        body["messages"].as_array().unwrap().last().unwrap()["content"]
                            .as_str()
                            .unwrap(),
                    )
                    .unwrap();
                    response = reply(vec![call(
                        "read",
                        "read_node",
                        json!({"node":result["targets"][0]}),
                    )]);
                }
                if response == json!({"__keep_rationale":true}) {
                    let messages = requests.last().unwrap().body["messages"]
                        .as_array()
                        .unwrap();
                    let uuid = messages
                        .iter()
                        .filter(|m| m["role"] == "tool")
                        .filter_map(|m| m["content"].as_str())
                        .find_map(|s| {
                            s.split_once("rationale set to exactly ")
                                .and_then(|(_, s)| s.split_whitespace().next())
                        })
                        .expect("rationale correction");
                    uuid::Uuid::parse_str(uuid).unwrap();
                    response = reply(vec![call(
                        "keep",
                        "submit_result",
                        json!({"result":{"status":"success","rationale":uuid}}),
                    )]);
                }
                if let Some(index) = response.get("__finish_search").and_then(Value::as_u64) {
                    let messages = requests.last().unwrap().body["messages"]
                        .as_array()
                        .unwrap();
                    let search = messages
                        .iter()
                        .filter(|m| m["role"] == "tool")
                        .filter_map(|m| serde_json::from_str::<Value>(m["content"].as_str()?).ok())
                        .filter(|r| r.get("matches").is_some())
                        .nth(index as usize)
                        .expect("delivered search page");
                    let used = if response["use_first"] == true {
                        json!([search["matches"][0]["tag"]])
                    } else {
                        json!([])
                    };
                    response = reply(vec![call(
                        "finish",
                        "finish_search",
                        json!({"search_id":search["search_id"], "used":used}),
                    )]);
                }
                let status = response
                    .as_object_mut()
                    .and_then(|object| object.remove("__http_status"))
                    .and_then(|value| value.as_u64())
                    .unwrap_or(200);
                let body = response.to_string();
                write!(stream, "HTTP/1.1 {status} Mock Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            requests
        });
        Self { endpoint, thread }
    }

    // {cite}`habeas:util`
    fn finish(self) -> Vec<Request> {
        self.thread.join().unwrap()
    }
}

// {test}`requirements.authoring.invocation`
struct Fixture {
    temp: TempDir,
    project: PathBuf,
    config: PathBuf,
    state: PathBuf,
    evidence: PathBuf,
    original: String,
}

impl Fixture {
    // {test}`requirements.authoring.persistence`
    fn new(endpoint: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let config = temp.path().join("config");
        let state = temp.path().join("state");
        for path in [
            project.join("md"),
            project.join("src"),
            project.join("evidence"),
            config.join("habeas"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = 'fixture'\nversion = '0.1.0'\n",
        )
        .unwrap();
        fs::write(project.join("book.toml"), "[book]\nsrc = 'md'\n").unwrap();
        fs::write(
            project.join("md/SUMMARY.md"),
            "# Summary\n\n- [Requirements](requirements.md)\n- [Terms](terms.md)\n",
        )
        .unwrap();
        fs::write(
            project.join("md/requirements.md"),
            format!(":::{{req}} ready\n{REQUIREMENT}\n:::\n"),
        )
        .unwrap();
        fs::write(
            project.join("md/terms.md"),
            ":::{definition} readiness\n:phrase: readiness\n\nSECRET_DEFINITION_TEXT.\n:::\n",
        )
        .unwrap();
        fs::write(project.join("src/lib.rs"), "// {impl}`requirements.ready`\n// :::{fixme} requirements.ready\n// :github: example/app#125\n// One acknowledged gap.\n// :::\npub fn ready() {}\n// {test}`requirements.ready`\nfn ready_test() {}\n").unwrap();
        fs::write(
            project.join("extra.txt"),
            (1..=12)
                .map(|line| {
                    if line == 6 {
                        "SECRET_SOURCE_PAYLOAD needle".to_owned()
                    } else {
                        format!("context line {line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let original = json!({"requirement":REQUIREMENT,"determination":false,
            "rationale":"OLD_RATIONALE_MUST_NOT_REACH_MODEL", "references":"0".repeat(64), "inputs":[]})
        .to_string();
        let evidence = project.join(format!("evidence/{SUBJECT}.json"));
        fs::write(&evidence, &original).unwrap();
        fs::write(config.join("habeas/config.toml"), format!(
            "version = 1\n[authoring]\ndefault = 'mock'\n[authoring.configs.mock]\npolicy = 'once'\nbackend = 'ollama'\nmodel = '{MODEL}'\nendpoint = '{endpoint}'\napi_key_env = 'HABEAS_TEST_MODEL_KEY'\n[authoring.configs.mock.options]\ntemperature = 0.25\nnum_ctx = 4096\nthink = false\n")).unwrap();
        Self {
            temp,
            project,
            config,
            state,
            evidence,
            original,
        }
    }

    // {test}`requirements.authoring.invocation`
    // {test}`requirements.authoring.deterministic_validation`
    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    // {test}`requirements.authoring.invocation`
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_habeas"));
        command
            .current_dir(&self.project)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("XDG_STATE_HOME", &self.state)
            .env("APPDATA", &self.config)
            .env("LOCALAPPDATA", &self.state)
            .env("HOME", self.temp.path())
            .env("HABEAS_TEST_MODEL_KEY", AUTH)
            // No test contacts GitHub: nothing listens on this port, so
            // issues are unreachable and count as open.
            .env("HABEAS_GITHUB_API_URL", "http://127.0.0.1:9");
        command
    }

    // {cite}`habeas:util`
    fn usage(&self) -> Value {
        let directory = if cfg!(windows) {
            self.state.join("habeas/state/authoring/usage")
        } else {
            self.state.join("habeas/authoring/usage")
        };
        let files = fs::read_dir(directory)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(files.len(), 1);
        serde_json::from_slice(&fs::read(files[0].path()).unwrap()).unwrap()
    }
}

// {cite}`habeas:util`
fn definition_result(determination: Value, rationale: &str) -> Value {
    match determination {
        Value::Bool(true) => {
            json!({"status":"success","rationale":rationale})
        }
        Value::Bool(false) => {
            json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":rationale}]})
        }
        other => {
            json!({"status":"acknowledged_gap","entries":other["FIXME"],"rationale":rationale})
        }
    }
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments}})
}

// {cite}`habeas:util`
fn successful_review() -> Value {
    reply(vec![call(
        "done",
        "submit_result",
        json!({"result":{"status":"success","rationale":"The criterion is satisfied."}}),
    )])
}

fn reply(calls: Vec<Value>) -> Value {
    json!({"model":MODEL,"created_at":"2026-01-01T00:00:00Z",
        "message":{"role":"assistant","content":"review complete","tool_calls":calls},
        "done":true,"done_reason":"stop","prompt_eval_count":11,"eval_count":7})
}

// {test}`requirements.authoring.mandatory_inputs`
// {test}`requirements.authoring.reference_index`
// {test}`requirements.authoring.delivered_inputs`
// {test}`requirements.authoring.fixme_inputs`
// {test}`requirements.authoring.complete_initial_bundle`
#[test]
// {test}`requirements.authoring.no_line_numbers`
fn behavioral_review_discovers_implementation_locations_without_receiving_their_bodies() {
    let server = Server::start(vec![
        reply(vec![call(
            "locate",
            "outgoing_edges",
            json!({"data":{"Requirement":SUBJECT},"label":"Implements"}),
        )]),
        json!({"__read_edge_target":true}),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale": "The tests check the requirement."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    assert_eq!(requests.len(), 3);
    let prompt = prompt_text(&requests[0].body);
    assert!(prompt.contains("fn ready_test()"));
    assert!(prompt.contains("One acknowledged gap."));
    assert!(!prompt.contains("pub fn ready()"));
    let tool_result = |request: &Request| -> Value {
        let message = request.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")
            .unwrap();
        serde_json::from_str(message["content"].as_str().unwrap()).unwrap()
    };
    let locations = tool_result(&requests[1]);
    assert_eq!(
        locations.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["targets"]
    );
    assert_eq!(locations["targets"].as_array().unwrap().len(), 1);
    for text in [
        REQUIREMENT,
        "One acknowledged gap.",
        "pub fn ready()",
        "\"input\"",
        "\"inputs\"",
    ] {
        assert!(!locations.to_string().contains(text), "{locations:#}");
    }
    let read = tool_result(&requests[2]);
    assert!(read["text"].as_str().unwrap().contains("pub fn ready()"));
    assert_eq!(read["file"], "src/lib.rs");
    assert_eq!(read["selector"], "fn[ready]");
    let record: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    let inputs = record["inputs"].as_array().unwrap();
    assert!(
        inputs
            .contains(&habeas::outline_input(&fixture.project, "src/lib.rs", "fn[ready]").unwrap())
    );
    assert!(locations["targets"][0].is_u64());
    assert_eq!(
        inputs
            .iter()
            .filter(|input| input["file"] == "src/lib.rs" && input["item"] == "fn[ready]")
            .count(),
        1
    );
    assert_eq!(
        fixture.usage()["provider_usage"]["tools"]["outgoing_edges"]["calls"],
        1
    );
}

// {test}`requirements.authoring.configuration_precedence.credentials`
// {test}`requirements.authoring.invocation.completion`
// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.github_reads.acknowledgments`
// {test}`requirements.authoring.usage_storage.privacy`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.persistence.destination`
// {test}`requirements.authoring.complete_initial_bundle`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.additional_read`
// {test}`requirements.authoring.acknowledged_gap`
// {test}`requirements.authoring.configuration_precedence`
// {test}`requirements.authoring.rig_configuration_mapping`
// {test}`requirements.authoring.configuration_storage`
// {test}`requirements.authoring.initial_prompt`
// {test}`requirements.ci.review_criteria`
// {test}`requirements.authoring.delivered_inputs`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.usage_inputs`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.mandatory_inputs`
// {test}`requirements.authoring.github_reads`
// {test}`requirements.configuration.serialization`
// {test}`requirements.ci.fixme_implementation_gap`
// {test}`requirements.sdk.habeas.assessment_policy`
#[test]
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.reporting`
// {test}`requirements.sdk.habeas.evidence_format`
fn ollama_cli_delivers_sources_records_fixme_and_keeps_usage_content_free() {
    let server = Server::start(vec![
        reply(vec![
            call("list", "list_sources", json!({})),
            call(
                "search",
                "search_text",
                json!({"path":"extra.txt","pattern":"needle"}),
            ),
            call(
                "read",
                "read_node",
                json!({"path":"extra.txt","location":"line@36a3bca8a276"}),
            ),
            call(
                "repeat",
                "read_node",
                json!({"path":"extra.txt","location":"line@36a3bca8a276"}),
            ),
            call("missing", "read_node", json!({"path":"absent.txt"})),
        ]),
        json!({"__finish_search":0}),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"acknowledged_gap","entries":["example/app#125"],"rationale":"SECRET_RATIONALE: `src/lib.rs#fn[ready_test]` has no assertion of the returned result; the acknowledgment at `src/lib.rs#fn[ready]` names this testing gap."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        &source,
        fs::read_to_string(&source).unwrap().replace(
            "One acknowledged gap.",
            "The readiness test has no assertion of the returned result.",
        ),
    )
    .unwrap();
    let user_config = fixture.config.join("habeas/config.toml");
    let configured = fs::read(&user_config).unwrap();
    let output = fixture.run(&["author-evidence", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The user configuration, with its environment-resolved key, is not
    // rewritten.
    assert_eq!(fs::read(&user_config).unwrap(), configured);
    let requests = server.finish();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert!(request.headers.starts_with("POST /api/chat HTTP/1.1\r\n"));
        assert!(request.headers.to_ascii_lowercase().contains(&format!(
            "authorization: bearer {}",
            AUTH.to_ascii_lowercase()
        )));
        assert_eq!(request.body["model"], MODEL);
        assert_eq!(request.body["options"]["temperature"], 0.25);
        assert_eq!(request.body["options"]["num_ctx"], 4096);
        assert_eq!(request.body["think"], false);
        assert_eq!(request.body["stream"], false);
    }
    let prompt = prompt_text(&requests[0].body);
    for text in [
        "Assess only the requirement's observable behavioral obligations.",
        REQUIREMENT,
        "SECRET_DEFINITION_TEXT",
        "fn ready_test()",
        "Call submit_result with the chosen variant",
        r#"Set result.status to "success", "acknowledged_gap", or "failed"."#,
        r#"set each correction's kind to "add_reference" or "manual"."#,
    ] {
        assert!(prompt.contains(text), "prompt missing {text}");
    }
    assert!(!prompt.contains("pub fn ready()"), "{prompt}");
    assert!(!prompt.contains("OLD_RATIONALE_MUST_NOT_REACH_MODEL"));
    let mut tools = requests[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    tools.sort();
    assert_eq!(
        tools,
        [
            "finish_search",
            "get_next_page",
            "github",
            "list_sources",
            "lookup_requirements",
            "outgoing_edges",
            "outline_source",
            "read_node",
            "run_named_query",
            "search_structure",
            "search_text",
            "submit_result"
        ]
    );
    let results = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 5);
    let result_json =
        |i: usize| serde_json::from_str::<Value>(results[i]["content"].as_str().unwrap()).unwrap();
    assert!(
        result_json(0)["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["data"]["Source"]["resource"]["location"] == "extra.txt")
    );
    let hit = &result_json(1)["matches"][0];
    assert!(hit["node"].is_u64());
    assert_eq!(hit["selector"], result_json(2)["selector"]);
    assert_eq!(hit["selector"], "line@36a3bca8a276");
    assert!(hit["excerpt"].as_str().unwrap().contains("needle"));
    assert!(results.iter().any(|message| {
        message["content"]
            .as_str()
            .unwrap()
            .contains("SECRET_SOURCE_PAYLOAD")
    }));
    assert!(results.iter().any(|message| {
        message["content"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("no such file")
    }));

    let evidence = common::subject_record(&fixture.evidence);
    assert_eq!(
        evidence["determination"],
        json!({"FIXME":["example/app#125"]})
    );
    assert_eq!(
        evidence["criteria"]["behavioral"]["output"]["rationale"],
        "SECRET_RATIONALE: `src/lib.rs#fn[ready_test]` has no assertion of the returned result; the acknowledgment at `src/lib.rs#fn[ready]` names this testing gap."
    );
    assert_eq!(evidence["requirement"], REQUIREMENT);
    let inputs = evidence["inputs"].as_array().unwrap();
    assert!(
        inputs
            .iter()
            .any(|input| input["file"] == "src/lib.rs" && input["item"] == "fn[ready_test]"),
        "{inputs:#?}"
    );
    assert!(!evidence.to_string().contains("SECRET_SOURCE_PAYLOAD"));
    for input in inputs.iter().filter(|input| input.get("file").is_some()) {
        assert!(
            input.get("text").is_none() && input["hash"].is_string(),
            "{input}"
        );
    }
    // The acknowledgment has its own metadata alongside the implementation root.
    assert!(prompt.contains(":github: example/app#125"));
    assert!(prompt.contains("The readiness test has no assertion of the returned result."));
    // GitHub is unreachable, so the issue is supplied as open, but the state
    // is not recorded.
    assert!(
        prompt.contains("\"reference\": \"example/app#125\"")
            && prompt.contains("\"state\": \"open\""),
        "{prompt}"
    );
    assert!(!evidence.to_string().contains("github_issues"));
    assert!(!fixture.usage().to_string().contains("github_issues"));
    assert!(
        inputs
            .iter()
            .any(|input| input["file"] == "src/lib.rs" && input["item"] == "fn[ready]"),
        "{inputs:#?}"
    );
    // CI accepts the FIXME judgment: its evidence has no validation error.
    let report = habeas::validate_repository(&fixture.project).unwrap();
    let label = format!("evidence/{SUBJECT}.json");
    assert!(
        !report.errors.iter().any(|error| error.contains(&label)),
        "{:#?}",
        report.errors
    );
    // The same record with a false determination is rejected.
    let mut rejected = evidence.clone();
    rejected["determination"] = json!(false);
    let accepted = fs::read(&fixture.evidence).unwrap();
    fs::write(&fixture.evidence, rejected.to_string()).unwrap();
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(
        report.errors.iter().any(|error| error.contains(&label)),
        "{:#?}",
        report.errors
    );
    fs::write(&fixture.evidence, accepted).unwrap();
    assert!(
        inputs
            .iter()
            .any(|input| input["definition"] == "terms.readiness")
    );
    let extra = inputs
        .iter()
        .filter(|input| input["file"] == "extra.txt")
        .collect::<Vec<_>>();
    // The search only locates lines and records nothing; the reads cover
    // lines 10-12, one plain-text line node each, and the repeated delivery
    // is recorded once, by selector and hash only.
    assert_eq!(
        extra,
        habeas::outline_inputs_for_lines(&fixture.project, "extra.txt", 6, 6)
            .unwrap()
            .iter()
            .collect::<Vec<_>>(),
        "repeated delivery is deduplicated in evidence"
    );
    assert!(
        !evidence["inputs"]
            .to_string()
            .contains("SECRET_SOURCE_PAYLOAD")
    );
    assert!(
        !inputs
            .iter()
            .any(|input| input["file"] == "absent.txt" || input["file"] == ".")
    );

    let usage = fixture.usage();
    for private in [
        "The readiness test has no assertion of the returned result.",
        "Assess only the requirement's observable behavioral obligations.",
        "review complete",
    ] {
        assert!(!usage.to_string().contains(private));
    }

    assert_eq!(usage["outcome"], "completed");
    assert_eq!(usage["determination"], "FIXME");
    assert_eq!(usage["evidence_written"], true);
    assert_eq!(usage["provider_usage"]["attempts"], 4);
    assert_eq!(usage["provider_usage"]["tools"]["read_node"]["calls"], 3);

    // The directory listing counts as a tool call but is not an input.
    assert_eq!(usage["provider_usage"]["tools"]["list_sources"]["calls"], 1);
    assert_eq!(usage["provider_usage"]["tools"]["search_text"]["calls"], 1);
    assert_eq!(
        usage["provider_usage"]["tools"]["finish_search"]["calls"],
        1
    );
    let usage_stats = &usage["provider_usage"];
    let opening = requests[0].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|m| m["content"].as_str()?.split_once("# Mandatory inputs"))
        .unwrap()
        .1
        .trim_start();
    let initial = serde_json::Deserializer::from_str(opening)
        .into_iter::<Vec<Value>>()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        usage_stats["prepared_inputs"],
        3 + initial.len() + result_json(1)["matches"].as_array().unwrap().len() + 2
    );
    let finished = requests[2].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert_eq!(
        usage_stats["tools"]["finish_search"]["result_bytes"],
        finished.len()
    );
    assert_eq!(
        usage_stats["delivered_inputs"],
        usage_stats["prepared_inputs"]
    );
    let tools = &usage["provider_usage"]["tools"];
    for (name, range) in [
        ("list_sources", 0..1),
        ("search_text", 1..2),
        ("read_node", 2..5),
    ] {
        let bytes: usize = results[range.clone()]
            .iter()
            .map(|message| message["content"].as_str().unwrap().len())
            .sum();
        assert_eq!(
            tools[name],
            json!({"calls": range.len(), "result_bytes": bytes})
        );
    }
    assert_eq!(
        tools["submit_result"],
        json!({"calls": 2, "result_bytes": 0})
    );
    assert_eq!(usage["provider_usage"]["input_tokens"]["reported"], 33);
    assert_eq!(usage["provider_usage"]["output_tokens"]["reported"], 21);
    assert_eq!(
        usage["provider_usage"]["input_tokens"]["missing_attempts"],
        0
    );
    let serialized = usage.to_string();
    for secret in [
        "SECRET_REQUIREMENT_TEXT",
        "SECRET_DEFINITION_TEXT",
        "SECRET_SOURCE_PAYLOAD",
        "SECRET_RATIONALE",
        AUTH,
        "#125",
    ] {
        assert!(
            !serialized.contains(secret),
            "usage contains source or credential content: {secret}"
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(MODEL) && stdout.contains("Evidence:") && stdout.contains("Usage:"));
    // By default the report names the subject and backend and identifies the
    // evidence file it wrote.
    assert!(
        stdout.starts_with(&format!("{SUBJECT}: ollama / {MODEL}")),
        "{stdout}"
    );
    let evidence = stdout
        .lines()
        .find_map(|line| line.strip_prefix("Evidence: "))
        .unwrap();
    assert!(
        evidence.ends_with(&format!("evidence/{SUBJECT}.json")),
        "{stdout}"
    );
    assert_eq!(
        fs::canonicalize(evidence).unwrap(),
        fs::canonicalize(fixture.project.join(format!("evidence/{SUBJECT}.json"))).unwrap()
    );
}

// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.acknowledged_gap`
#[test]
fn acknowledged_empty_input_boundary_is_explained_and_accepted() {
    let rationale = "`src/lib.rs#fn[ready_test]` checks nonempty input but omits the required empty-string boundary. The acknowledgment tracks that test gap as example/app#125.";
    let server = Server::start(vec![reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":{"status":"acknowledged_gap","entries":["example/app#125"],"rationale":rationale}}),
    )])]);
    let fixture = Fixture::new(&server.endpoint);
    common::coverage_setup(&fixture.project);
    fs::write(fixture.project.join("md/requirements.md"), ":::{req} ready\nThe readiness check MUST accept every string, including the empty string.\n:::\n").unwrap();
    fs::write(fixture.project.join("src/lib.rs"), "// {impl}`requirements.ready`\n// :::{fixme} requirements.ready\n// :github: example/app#125\n// The empty-string boundary is not tested.\n// :::\npub fn ready(input: &str) -> bool { !input.is_empty() }\n// {test}`requirements.ready`\nfn ready_test() { assert!(ready(\"nonempty\")); }\n").unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    let prompt = prompt_text(&requests[0].body);
    assert!(prompt.contains("The empty-string boundary is not tested."));
    assert!(prompt.contains("fn ready_test()"));
    assert!(prompt.contains("example/app#125"));
    assert!(!prompt.contains("!input.is_empty()"));
    let record = common::subject_record(&fixture.evidence);
    assert_eq!(
        record["determination"],
        json!({"FIXME":["example/app#125"]})
    );
    assert_eq!(
        record["criteria"]["behavioral"]["output"]["rationale"],
        rationale
    );
    assert!(
        record["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|input| input["file"] == "src/lib.rs" && input["item"] == "fn[ready_test]")
    );
    assert!(
        record["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|input| input["file"] == "src/lib.rs" && input["item"] == "fn[ready]")
    );
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

// {test}`requirements.authoring.configuration_precedence.workspace_only`
// {test}`requirements.configuration.workspace_location`
// {test}`requirements.authoring.configuration`
// {test}`requirements.configuration.workspace_structure`
// {test}`requirements.authoring.configuration_precedence`
// {test}`requirements.authoring.credentials`
// {test}`requirements.authoring.provider`
// {test}`requirements.authoring.rig_configuration_mapping`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.configuration.serialization`
#[test]
// {test}`requirements.configuration.documentation`
fn authoring_uses_nearest_workspace_configuration_without_a_user_file() {
    let server = Server::start(vec![reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":{"status":"success","rationale":"The supplied sources support the subject."}}),
    )])]);
    let fixture = Fixture::new(&server.endpoint);
    fs::remove_file(fixture.config.join("habeas/config.toml")).unwrap();
    fs::write(
        fixture.project.join("habeas.toml"),
        "version = 1\n[authoring]\ndefault = 'missing-parent-choice'\n",
    )
    .unwrap();
    let nested = fixture.project.join("src/nested");
    fs::create_dir(&nested).unwrap();
    let workspace = nested.join("habeas.toml");
    fs::write(
        &workspace,
        format!(
            "version = 1\n[authoring]\ndefault = 'workspace'\n[authoring.configs.workspace]\npolicy = 'once'\nbackend = 'ollama'\nmodel = 'workspace-model'\nendpoint = '{}'\napi_key = 'WORKSPACE_LITERAL_KEY'\n",
            server.endpoint
        ),
    )
    .unwrap();
    let configurations = [fixture.project.join("habeas.toml"), workspace.clone()];
    let before = configurations
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    let output = fixture
        .command()
        .current_dir(&nested)
        .args(["author", SUBJECT])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    // Running the configured feature rewrites neither configuration file,
    // and creates no user configuration.
    for (path, before) in configurations.iter().zip(&before) {
        assert_eq!(&fs::read(path).unwrap(), before, "{}", path.display());
    }
    assert!(!fixture.config.join("habeas/config.toml").exists());
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["model"], "workspace-model");
    assert!(requests[0].headers.contains("WORKSPACE_LITERAL_KEY"));
    assert!(
        !requests[0]
            .body
            .to_string()
            .contains("WORKSPACE_LITERAL_KEY")
    );
    let usage = fixture.usage();
    assert_eq!(usage["model"], "workspace-model");
    for text in [
        usage.to_string(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ] {
        assert!(!text.contains("WORKSPACE_LITERAL_KEY"), "{text}");
    }
}

// {test}`requirements.authoring.invocation.completion`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.configuration`
#[test]
// {test}`requirements.authoring.configuration_precedence`
fn an_explicit_configuration_selects_the_nondefault_workspace_profile() {
    let server = Server::start(vec![reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":{"status":"success","rationale":"The supplied sources support the subject."}}),
    )])]);
    let fixture = Fixture::new(&server.endpoint);
    fs::remove_file(fixture.config.join("habeas/config.toml")).unwrap();
    let nested = fixture.project.join("src/nested");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("habeas.toml"), format!(
        "version = 1\n[authoring]\ndefault = 'default'\n[authoring.configs.default]\nbackend = 'ollama'\nmodel = 'WRONG_DEFAULT_MODEL'\nendpoint = 'http://127.0.0.1:9'\n[authoring.configs.alternate]\npolicy = 'once'\nbackend = 'ollama'\nmodel = 'alternate-model'\nendpoint = '{}'\napi_key = 'ALTERNATE_TEST_KEY'\n", server.endpoint
    )).unwrap();
    let output = fixture
        .command()
        .current_dir(&nested)
        .args(["author", SUBJECT, "--config", "alternate", "--force"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        report.contains(&format!("{SUBJECT}: ollama / alternate-model;")),
        "{report}"
    );
    assert!(!report.contains("WRONG_DEFAULT_MODEL"), "{report}");
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["model"], "alternate-model");
    assert!(requests[0].headers.contains("ALTERNATE_TEST_KEY"));
    assert_eq!(fixture.usage()["model"], "alternate-model");
    assert_eq!(fixture.usage()["backend"], "ollama");
}

// {test}`requirements.authoring.configuration`
#[test]
// {test}`requirements.authoring.configuration_precedence.errors`
fn version_only_configurations_cannot_author_needed_evidence() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    fs::write(fixture.config.join("habeas/config.toml"), "version = 1\n").unwrap();
    fs::write(fixture.project.join("habeas.toml"), "version = 1\n").unwrap();
    let before = fs::read(&fixture.evidence).unwrap();
    for args in [&["author", SUBJECT][..], &["author", "--all"]] {
        let output = fixture.run(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no authoring configuration"),
            "{output:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        for expected in [
            fixture
                .config
                .join("habeas/config.toml")
                .display()
                .to_string(),
            fixture.project.join("habeas.toml").display().to_string(),
            "editing-the-file".into(),
        ] {
            assert!(stderr.contains(&expected), "{stderr}");
        }
        assert_eq!(fs::read(&fixture.evidence).unwrap(), before);
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}

// {test}`requirements.authoring.read_denial`
// {test}`requirements.authoring.structural_search`
// {test}`requirements.authoring.source_tools`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.tool_descriptions.special_cases`
#[test]
// {test}`requirements.authoring.no_line_numbers`
// {test}`requirements.authoring.tool_descriptions.common_case`
fn explicit_ignored_reads_return_an_error_and_the_assessment_continues() {
    let tool = "read_node";
    let arguments = json!({"path":"untracked.txt"});
    let server = Server::start(vec![
        reply(vec![
            call("denied", tool, arguments),
            call("missing", tool, json!({"path":"missing.rs"})),
            call("malformed", tool, json!({"node":"wrong"})),
            call("listing", "list_sources", json!({})),
            call("text", "search_text", json!({"pattern":"hidden source"})),
            call(
                "structural",
                "search_structure",
                json!({"language":"rust","rule":{"rule":{"pattern":"hidden()"}}}),
            ),
        ]),
        json!({"__finish_search":0}),
        json!({"__finish_search":1}),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale": "The tracked sources support it."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    for args in [["init", "--quiet"], ["add", "."]] {
        let git = Command::new("git")
            .current_dir(&fixture.project)
            .args(args)
            .output()
            .unwrap();
        assert!(git.status.success(), "{git:?}");
    }
    fs::write(fixture.project.join("untracked.txt"), "hidden source\n").unwrap();
    fs::write(fixture.project.join(".gitignore"), "untracked.txt\n").unwrap();
    fs::write(
        fixture.project.join("hidden.rs"),
        "fn hidden_code() { hidden(); }\n",
    )
    .unwrap();
    fs::write(
        fixture.project.join(".gitignore"),
        "untracked.txt\nhidden.rs\n",
    )
    .unwrap();
    let output = fixture.run(&["author", SUBJECT, "--stdout"]);
    assert!(output.status.success(), "{tool}: {output:?}");
    let requests = server.finish();
    assert_eq!(requests.len(), 4, "{tool}");
    let results: Vec<_> = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(results.len(), 6);
    let second = results[0];
    assert!(
        results[1].contains("missing.rs")
            && (results[1].contains("No such file")
                || results[1].contains("not found")
                || results[1].contains("cannot find")),
        "{results:?}"
    );
    assert!(results[2].contains("invalid node ID"), "{}", results[2]);
    for text in &results[..3] {
        assert!(!text.contains("line 1") && !text.contains(":1:"), "{text}");
    }
    assert!(!results[3].contains("untracked.txt") && !results[3].contains("hidden.rs"));
    for text in &results[4..] {
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap()["matches"],
            json!([])
        );
    }
    let descriptions = requests[0].body["tools"].as_array().unwrap();
    for name in ["github", "lookup_requirements", "run_named_query"] {
        let d = descriptions
            .iter()
            .find(|x| x["function"]["name"] == name)
            .unwrap()["function"]["description"]
            .as_str()
            .unwrap();
        let expected: &[&str] = match name {
            "lookup_requirements" => &[
                "Find requirement and example nodes by optional selection, a name or glob",
                "Pass it to read_node for the declaration or outgoing_edges for its references",
                "requirements.sdk.**",
                "node and data",
                "read_node",
                "outgoing_edges",
            ],
            "run_named_query" => &[
                "Use a declared query to inspect the sites of a distributed requirement",
                "Supply query as <requirement>/<query>, for example requirements.parser/functions",
                "node and data",
                "read_node",
            ],
            "github" => &[
                "Inspect a project issue when reviewing an acknowledgment",
                "Supply issue as owner/repository#number, for example org/project#42",
                "title, opening post and state",
            ],
            _ => unreachable!(),
        };
        for phrase in expected {
            assert!(d.contains(phrase), "{d}");
        }
        for rare in ["excluded", "redaction", "paging", "failure"] {
            assert!(!d.contains(rare), "{d}");
        }
    }
    assert!(
        second.contains("untracked.txt") && second.contains("excluded"),
        "{tool}: {second}"
    );
    assert!(!second.contains("hidden source"), "{tool}: {second}");
    let evidence = String::from_utf8_lossy(&output.stdout);
    assert!(!evidence.contains("untracked"), "{tool}: {evidence}");
    let usage = fixture.usage();
    assert_eq!(usage["outcome"], "completed", "{tool}: {usage}");
    assert_eq!(usage["provider_usage"]["attempts"], 5, "{tool}: {usage}");
}

// {test}`requirements.authoring.read_denial`
#[test]
fn explicit_source_addresses_report_exclusion_reasons_across_agent_tools() {
    let mut calls = vec![
        call(
            "metadata",
            "read_node",
            json!({"data":{"Source":{"resource":{"scheme":"repo","location":".git/config"},"selector":""}}}),
        ),
        call("escape", "outline_source", json!({"path":"../outside.rs"})),
        call(
            "child",
            "read_node",
            json!({"path":"ignored.rs","location":"fn[item]"}),
        ),
        call(
            "edges",
            "outgoing_edges",
            json!({"path":"ignored.rs","label":"Implements"}),
        ),
        call("argument", "outline_source", json!({"path":false})),
    ];
    #[cfg(unix)]
    calls.push(call(
        "symlink",
        "read_node",
        json!({"path":"outside-link.rs"}),
    ));
    let server = Server::start(vec![
        reply(calls),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"Existing tests check readiness."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    fs::create_dir_all(fixture.project.join(".git")).unwrap();
    fs::write(fixture.project.join(".git/config"), "do not disclose").unwrap();
    fs::write(fixture.project.join(".gitignore"), "ignored.rs\n").unwrap();
    fs::write(fixture.project.join("ignored.rs"), "fn item() {}").unwrap();
    #[cfg(unix)]
    {
        let outside = fixture.temp.path().join("outside.rs");
        fs::write(&outside, "do not disclose").unwrap();
        std::os::unix::fs::symlink(outside, fixture.project.join("outside-link.rs")).unwrap();
    }
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    let messages: Vec<_> = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    for (index, (path, reason)) in [
        (".git/config", "excluded"),
        ("../outside.rs", "relative"),
        ("ignored.rs", "excluded"),
        ("ignored.rs", "excluded"),
        ("path", "string"),
    ]
    .into_iter()
    .enumerate()
    {
        let message = messages[index];
        assert!(
            message.contains(path) && message.contains(reason),
            "{message}"
        );
    }
    #[cfg(unix)]
    assert!(
        messages[5].contains("outside-link.rs")
            && messages[5].contains("outside the selected root"),
        "{}",
        messages[5]
    );
    let evidence = fs::read_to_string(&fixture.evidence).unwrap();
    for path in [
        ".git/config",
        "../outside.rs",
        "outside-link.rs",
        "ignored.rs",
        "do not disclose",
    ] {
        assert!(!evidence.contains(path));
    }
}

// {test}`requirements.authoring.no_line_numbers`
#[test]
fn source_tool_results_use_selectors_and_keep_locations_inside_quoted_code() {
    let server = Server::start(vec![
        reply(vec![
            call(
                "read",
                "read_node",
                json!({"path":"quoted.rs","location":"fn[kept]"}),
            ),
            call("outline", "outline_source", json!({"path":"quoted.rs"})),
            call(
                "text",
                "search_text",
                json!({"path":"quoted.rs","pattern":"src/lib.rs:123"}),
            ),
            call(
                "ast",
                "search_structure",
                json!({"path":"quoted.rs","language":"rust","rule":{"rule":{"pattern":"consume($A)"}}}),
            ),
            call(
                "typo",
                "read_node",
                json!({"path":"quoted.rs","location":"fn[missing]"}),
            ),
            call(
                "invalid",
                "outline_source",
                json!({"path":"quoted.rs","location":"fn["}),
            ),
        ]),
        json!({"__finish_search":0}),
        json!({"__finish_search":1}),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"The tests cover the requirement."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(
        fixture.project.join("quoted.rs"),
        "fn kept() { consume(\"src/lib.rs:123\"); }\n",
    )
    .unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    let messages: Vec<_> = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    let position=regex::Regex::new(r#"(?i)\blines?\s+\d|\.rs:\d|"(?:line|column|line_start|line_end|start_line|end_line)"\s*:"#).unwrap();
    for (n, message) in messages.iter().enumerate() {
        if n < 4 {
            let mut body: Value = serde_json::from_str(message).unwrap();
            assert!(message.contains("fn[kept]"), "{message}");
            let quoted = match n {
                0 => body.as_object_mut().unwrap().remove("text"),
                2 | 3 => body["matches"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("excerpt"),
                _ => None,
            };
            if n != 1 {
                assert!(quoted.unwrap().as_str().unwrap().contains("src/lib.rs:123"));
            }
            assert!(!position.is_match(&body.to_string()), "{body}");
        } else {
            assert!(message.contains("quoted.rs#fn["), "{message}");
            assert!(!position.is_match(message), "{message}");
        }
    }
}

// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.reporting.stability`
// {test}`requirements.authoring.reporting.verbose`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.persistence.destination`
// {test}`requirements.authoring.negative_assessment`
// {test}`requirements.sdk.habeas.assessment_policy`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.persistence`
// {test}`requirements.ci.fixme_with_unacknowledged_gap`
// {test}`requirements.authoring.reporting`
#[test]
fn false_is_a_completed_assessment() {
    let server = Server::start(vec![reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"The test at `src/lib.rs#fn[full_queue]` checks refusal for a full positive-capacity queue without acknowledging its missing preservation assertion; `src/lib.rs` has no zero-capacity test."}]}}),
    )])]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(fixture.project.join("md/requirements.md"), ":::{req} ready\nInserting into a full queue MUST return false without overwriting its entries, including at zero capacity.\n:::\n").unwrap();
    fs::write(fixture.project.join("src/lib.rs"), "// {impl}`requirements.ready`\n// :::{fixme} requirements.ready\n// :github: example/app#125\n// The zero-capacity insertion test is missing.\n// :::\npub fn push(queue: &mut [u8], value: u8) -> bool {\n    queue[0] = value;\n    true\n}\n\n// {test}`requirements.ready`\n#[test]\nfn full_queue() { let mut queue = [1]; assert!(!push(&mut queue, 2)); }\n").unwrap();
    let output = fixture.run(&["author-evidence", SUBJECT, "--config", "mock"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    let prompt = prompt_text(&requests[0].body);
    assert!(prompt.contains("Failed with corrections otherwise."));
    assert!(!prompt.contains("FIXME(#125): zero-capacity insertion panics"));
    assert!(!prompt.contains("queue[0] = value"));
    assert!(prompt.contains("fn full_queue()"));
    let evidence: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    assert_eq!(evidence["determination"], false);
    assert!(!evidence["inputs"].as_array().unwrap().is_empty());
    assert!(
        evidence["rationale"]
            .as_str()
            .unwrap()
            .contains("without acknowledging")
    );
    for gap in [
        "src/lib.rs#fn[full_queue]",
        "missing preservation assertion",
        "`src/lib.rs` has no zero-capacity test",
    ] {
        assert!(evidence["rationale"].as_str().unwrap().contains(gap));
    }
    // Outline inputs record selectors and hashes, never the source text.
    assert!(
        evidence["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|input| input["item"].is_string() && input["hash"].is_string())
    );
    assert!(!evidence["inputs"].to_string().contains("FIXME(#125)"));
    assert_eq!(fixture.usage()["outcome"], "completed");
    assert_eq!(fixture.usage()["determination"], "false");
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&format!("{SUBJECT}: false")), "{stderr}");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(&format!("{SUBJECT}: false")),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("without acknowledging"),
        "{diagnostics}"
    );
    // CI rejects the false judgment even though a FIXME acknowledges one gap.
    let report = habeas::validate_repository(&fixture.project).unwrap();
    let evidence_file = format!("evidence/{SUBJECT}.json");
    let rejection = report
        .errors
        .iter()
        .find(|error| error.starts_with(&evidence_file) && error.contains("determination is false"))
        .unwrap_or_else(|| panic!("{:?}", report.errors));
    assert!(rejection.contains("without acknowledging"), "{rejection}");
}

// {test}`requirements.authoring.reassessment.paused`
// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.negative_assessment`
// {test}`requirements.sdk.habeas.assessment_policy`
#[test]
fn negative_assessment_records_additional_reads_and_fails_validation() {
    let rationale =
        "src/lib.rs implements readiness, but `extra.txt` shows the needle case is unhandled.";
    let server = Server::start(vec![
        reply(vec![call(
            "read",
            "read_node",
            json!({"path":"extra.txt","location":"line@36a3bca8a276"}),
        )]),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":rationale}]}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("paused for manual work: Fix the reported gap.")
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 2, "the model made one additional read");

    let evidence: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    assert_eq!(evidence["determination"], false);
    assert_eq!(
        evidence["corrections"],
        json!([{"kind":"manual","instruction":"Fix the reported gap.","rationale":rationale}])
    );
    assert!(evidence["rationale"].as_str().unwrap().ends_with(rationale));
    let inputs = evidence["inputs"].as_array().unwrap();
    // Every supplied input is saved: the mandatory sources and the additional read.
    assert!(
        inputs.iter().any(|input| input["file"] == "src/lib.rs"),
        "mandatory source input missing from {inputs:?}"
    );
    assert!(
        inputs
            .iter()
            .any(|input| input["definition"] == "terms.readiness")
    );
    for line in habeas::outline_inputs_for_lines(&fixture.project, "extra.txt", 6, 6).unwrap() {
        assert!(inputs.contains(&line), "additional read {line} missing");
    }
    assert_eq!(fixture.usage()["outcome"], "completed");
    assert_eq!(fixture.usage()["determination"], "false");

    // Ordinary evidence validation reports the written false determination.
    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert!(
        report.errors.iter().any(|error| error.contains(&format!(
            "evidence/{SUBJECT}.json: determination is false: Fix the reported gap. — {rationale}"
        ))),
        "{:?}",
        report.errors
    );
}

// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.negative_assessment`
// {test}`requirements.sdk.habeas.assessment_policy`
// {test}`requirements.sdk.graph.criteria.result_interpretation`
// {test}`requirements.cli.status`
#[test]
// {test}`requirements.sdk.habeas.evidence_conversion.legacy_freshness`
fn completed_inadequate_expiration_review_is_current_and_reported_by_status() {
    let rationale = "No test covers expired tokens.";
    let server = Server::start(vec![reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":rationale}]}}),
    )])]);
    let fixture = Fixture::new(&server.endpoint);
    common::coverage_setup(&fixture.project);
    fs::write(
        fixture.project.join("md/requirements.md"),
        ":::{req} ready\nExpired tokens MUST be rejected.\n:::\n",
    )
    .unwrap();
    fs::write(
        fixture.project.join("src/lib.rs"),
        "// {impl}`requirements.ready`\n\
         pub fn valid_token(now: u64, expiration: u64) -> bool { now < expiration }\n\
         // {test}`requirements.ready`\n\
         #[test]\n\
         fn unexpired_token() { assert!(valid_token(10, 20)); }\n",
    )
    .unwrap();
    let authored = fixture.run(&["author", SUBJECT]);
    assert!(authored.status.success(), "{authored:?}");
    assert_eq!(server.finish().len(), 1);
    assert_eq!(fixture.usage()["outcome"], "completed");
    let saved = fs::read(&fixture.evidence).unwrap();
    let value: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(value["determination"], false);
    assert_eq!(
        value["rationale"],
        format!("Fix the reported gap. — {rationale}")
    );
    assert_eq!(value["review_version"], "habeas-review-v1");

    let report = habeas::validate_repository(&fixture.project).unwrap();
    assert_eq!(
        report.errors,
        [format!(
            "evidence/{SUBJECT}.json: determination is false: Fix the reported gap. — {rationale}"
        )],
        "the completed review is rejected solely by HC's assessment policy"
    );
    let status = fixture.run(&["status", SUBJECT, "--all"]);
    assert!(status.status.success(), "{status:?}");
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("Determination false"), "{text}");
    assert!(text.contains(rationale), "{text}");
    assert!(!text.contains("Invalid"), "{text}");
    assert!(!text.contains("changed"), "{text}");
    assert_eq!(
        fs::read(&fixture.evidence).unwrap(),
        saved,
        "status must preserve the saved completed answer"
    );
}

/// The `index`th text block of requirement `name` in the authoring chapter.
// {test}`requirements.authoring.initial_prompt`
fn approved_text(name: &str, index: usize) -> &'static str {
    let chapter = include_str!("../md/requirements/authoring.md");
    let opening = format!(":::{{req}} {name}\n");
    let start = chapter.find(&opening).unwrap() + opening.len();
    let body = &chapter[start..];
    let body = &body[..body.find("\n:::\n").unwrap()];
    let block = body.split("```text\n").nth(index + 1).unwrap();
    block.split("\n```").next().unwrap()
}

// {test}`requirements.sdk.habeas.assessment_policy`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.invocation.completion`
// {test}`requirements.authoring.github_reads.acknowledgments`
// {test}`requirements.authoring.initial_prompt`
// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.authoring.habeas_background`
// {test}`requirements.authoring.fixme_inputs`
// {test}`requirements.authoring.invocation`
#[test]
fn initial_prompt_substitutes_subject_and_mandatory_inputs_into_the_template() {
    for (subject, kind, template, gap, failed) in [
        (SUBJECT, "requirement", "initial_prompt", false, false),
        (
            "requirements.ready_case",
            "example",
            "initial_prompt",
            false,
            false,
        ),
        (
            "requirements.ready_case",
            "example",
            "initial_prompt",
            true,
            false,
        ),
        (
            "requirements.ready_case",
            "example",
            "initial_prompt",
            false,
            true,
        ),
    ] {
        let subject_template = approved_text(template, 1);
        let template = approved_text(template, 0);
        let entries = json!(["Known boundary gap", "Known failure gap"]);
        let result = if failed {
            json!({"status":"failed", "corrections":[{"kind":"manual", "instruction":"Add the missing scenario check.", "rationale":"Scenario gap remains."}]})
        } else if gap {
            json!({"status":"acknowledged_gap","entries":entries,"rationale":"Acknowledged scenario gaps."})
        } else {
            json!({"status":"success","rationale":"covered"})
        };
        let server = Server::start(vec![reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":result}),
        )])]);
        let fixture = Fixture::new(&server.endpoint);
        fs::write(
            fixture.project.join("md/requirements.md"),
            format!(
                ":::{{req}} ready\n{REQUIREMENT}\n:::\n\n:::{{example}} ready_case\nCalling ready succeeds. {{cite}}`requirements.ready`\n:::\n"
            ),
        )
        .unwrap();
        if kind == "example" {
            let path = fixture.project.join("src/lib.rs");
            let mut source = fs::read_to_string(&path).unwrap().replace(
                "fn ready_test()",
                "// {test}`requirements.ready_case`\nfn ready_test()",
            );
            if gap {
                source = source.replace("fn ready_test()", "// :::{fixme} requirements.ready_case\n// Known boundary gap\n// :::\n// :::{fixme} requirements.ready_case\n// Known failure gap\n// :::\nfn ready_test()");
            }
            fs::write(path, source).unwrap();
        }
        let output = fixture.run(&["author", subject]);
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.starts_with(&format!("{subject}: ollama / {MODEL}")),
            "{stdout}"
        );
        let evidence_path = stdout
            .lines()
            .find_map(|line| line.strip_prefix("Evidence: "))
            .unwrap();
        assert_eq!(
            std::path::Path::new(evidence_path),
            fixture.project.join(format!("evidence/{subject}.json"))
        );
        let record: Value = serde_json::from_slice(&fs::read(evidence_path).unwrap()).unwrap();
        assert_eq!(
            record["determination"],
            if failed {
                json!(false)
            } else if gap {
                json!({"FIXME":entries})
            } else {
                json!(true)
            }
        );
        if kind == "example" {
            let report = habeas::validate_repository(&fixture.project).unwrap();
            let label = format!("evidence/{subject}.json:");
            let errors = report
                .errors
                .iter()
                .filter(|error| error.starts_with(&label))
                .collect::<Vec<_>>();
            if failed {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert!(
                    errors[0].contains("determination is false")
                        && errors[0].contains("Scenario gap remains."),
                    "{errors:?}"
                );
            } else {
                assert!(errors.is_empty(), "{errors:?}");
            }
        }
        let field = if kind == "requirement" {
            "requirement"
        } else {
            "example"
        };
        let other = if kind == "requirement" {
            "example"
        } else {
            "requirement"
        };
        assert!(record.get(other).is_none(), "{record}");
        assert_eq!(
            record[field],
            if kind == "requirement" {
                REQUIREMENT
            } else {
                "Calling ready succeeds. {cite}`requirements.ready`"
            }
        );
        let usage_path = stdout
            .lines()
            .find_map(|line| line.strip_prefix("Usage: "))
            .unwrap();
        let reported_usage: Value = serde_json::from_slice(&fs::read(usage_path).unwrap()).unwrap();
        assert_eq!(reported_usage, fixture.usage());
        let requests = server.finish();
        let (system, prompt) = opening(&requests[0].body);

        let task = if kind == "requirement" {
            format!(
                "{}\n\n{}\n{}",
                approved_text("behavioral_review", 0),
                approved_text("requirement_task", 0),
                approved_text("testing_bar", 0)
            )
        } else {
            approved_text("example_task", 0).to_owned()
        };
        // Apart from the substitutions, the system prompt is the first block
        // as written, with nothing that names the subject.
        let expected = template
            .replace("{{subject_kind}}", kind)
            .replace(
                "{{habeas_background}}",
                approved_text("habeas_background", 0),
            )
            .replace("{{reference_roles}}", approved_text("habeas_background", 1))
            .replace("{{subject_task}}", &task)
            .replace("{{judgment_rules}}", approved_text("judgment_rules", 0));
        assert!(!expected.contains("{{"), "{expected}");
        assert_eq!(system, expected);
        assert!(!system.contains(subject), "{system}");
        let acknowledgments: Value = serde_json::from_str(
            prompt
                .split_once("# Acknowledgments\n\n")
                .unwrap()
                .1
                .split_once("\n\n# Mandatory inputs")
                .unwrap()
                .0,
        )
        .unwrap();
        if kind == "requirement" {
            assert_eq!(
                acknowledgments,
                json!([{
                    "body": ":github: example/app#125\n One acknowledged gap.",
                    "file": "src/lib.rs",
                    "issues": [{"reference": "example/app#125", "state": "open"}],
                    "item": "fn[ready]",
                }])
            );
        } else if gap {
            let acknowledgments = acknowledgments.as_array().unwrap();
            assert_eq!(acknowledgments.len(), 2);
            for expected in ["Known boundary gap", "Known failure gap"] {
                assert!(
                    acknowledgments
                        .iter()
                        .any(|entry| entry["body"].as_str().unwrap().trim() == expected)
                );
            }
        } else {
            assert_eq!(acknowledgments, json!([]));
        }
        let (before, after) = subject_template.split_once("{{mandatory_inputs}}").unwrap();
        // The subject is not distributed, so its distributed task is empty.
        let roots = prompt
            .split_once("# Review roots\n\n")
            .and_then(|(_, tail)| tail.split_once("\n\n# Acknowledgments"))
            .map_or("", |(roots, _)| roots);
        let before = before
            .replace("{{review_roots}}", roots)
            .replace("{{subject_kind}}", kind)
            .replace("{{subject_name}}", subject)
            .replace("{{distributed_task}}", "")
            .replace(
                "{{acknowledgments}}",
                &serde_json::to_string_pretty(&acknowledgments).unwrap(),
            );
        assert!(
            before.contains(&format!("\nSubject: {kind} {subject}\n")),
            "{before}"
        );
        assert!(!before.contains("{{") && !after.contains("{{"));
        // Apart from the substitutions, the subject message is the second
        // block as written.
        assert!(prompt.starts_with(&before), "{prompt}");
        assert!(prompt.ends_with(after), "{prompt}");
        let metadata: Vec<Value> =
            serde_json::Deserializer::from_str(prompt.strip_prefix(&before).unwrap())
                .into_iter::<Vec<Value>>()
                .next()
                .unwrap()
                .unwrap();
        assert!(!metadata.is_empty());
        for address in &metadata {
            assert!(
                address["node"].is_u64() && address["data"].is_object(),
                "{address}"
            );
            assert!(address.get("line_start").is_none() && address.get("line_end").is_none());
        }
        // SDK inputs follow the task metadata in the same user message.
        assert!(prompt.contains("Node: "));
        assert!(prompt.contains(subject));
        if kind == "example" {
            assert!(prompt.contains(SUBJECT));
        } else {
            assert!(prompt.contains("terms.readiness"));
        }
    }
}

// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.batch`
#[test]
fn author_rejects_unknown_subjects_and_conflicting_targets() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    let output = fixture.run(&["author", "requirements.absent"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("requirements.absent"), "{stderr}");
    for args in [
        ["author", SUBJECT, "--all"],
        ["author", "--all", "--stdout"],
        ["author-evidence", SUBJECT, "--all"],
    ] {
        let output = fixture.run(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("cannot be used with"), "{stderr}");
    }
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
}

// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.usage_storage`
#[cfg(unix)]
#[test]
// {test}`requirements.configuration.state_location`
fn usage_record_identifies_its_run_and_unusable_state_is_reported() {
    let server = Server::start(vec![
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"covered"}}),
        )]);
        2
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let directory = fixture.state.join("habeas/authoring/usage");
    let files = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let usage: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
    let run_id = usage["run_id"].as_str().unwrap();
    assert!(!run_id.is_empty());
    assert_eq!(
        files[0].file_name().unwrap().to_str().unwrap(),
        format!("{run_id}.json"),
        "the record is named after its run"
    );
    assert_eq!(usage["version"], 3);
    assert_eq!(
        usage["project_root"],
        fixture.project.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(usage["subject"], SUBJECT);
    assert_eq!(usage["subject_kind"], "requirement");
    assert_eq!(usage["backend"], "ollama");
    assert_eq!(usage["model"], MODEL);
    assert_eq!(usage["evidence_output"], "file");
    let start = usage["start_time_ms"].as_u64().unwrap();
    let end = usage["end_time_ms"].as_u64().unwrap();
    assert!(start > 0 && start <= end, "{usage}");

    let first_bytes = fs::read(&files[0]).unwrap();
    let second = fixture.run(&["author", SUBJECT, "--force"]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(fs::read(&files[0]).unwrap(), first_bytes);
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
    server.finish();

    // A state location that cannot be determined or created is reported
    // before any model request, and no evidence is written.
    let blocker = fixture.temp.path().join("not-a-directory");
    fs::write(&blocker, "").unwrap();
    for (variable, value) in [
        ("XDG_STATE_HOME", Some(blocker.as_os_str())),
        ("XDG_STATE_HOME", None),
    ] {
        let mut command = fixture.command();
        match value {
            Some(value) => command.env(variable, value),
            None => command.env_remove(variable).env_remove("HOME"),
        };
        let output = command
            .args(["author", SUBJECT, "--force"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{value:?}: {output:?}");
        assert!(!output.stderr.is_empty(), "{value:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{value:?}: {output:?}");
    }
    let evidence = common::subject_record(&fixture.evidence);
    assert_eq!(
        evidence["criteria"]["behavioral"]["output"]["rationale"], "covered",
        "failed runs preserved the evidence"
    );
}

// {test}`requirements.authoring.usage_storage`
#[test]
// {test}`requirements.authoring.usage_storage.destination`
fn usage_record_of_an_early_failure_identifies_its_subject_kind() {
    // The configuration selection fails before sources are prepared or a
    // provider is connected.
    for stdout in [false, true] {
        let fixture = Fixture::new("http://127.0.0.1:1");
        let mut args = vec!["author", SUBJECT, "--force", "--config", "missing"];
        if stdout {
            args.push("--stdout");
        }
        let output = fixture.command().args(args).output().unwrap();
        assert!(!output.status.success(), "{output:?}");
        let directory = fixture.state.join("habeas/authoring/usage");
        let files = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1, "{output:?}");
        let usage: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
        assert_eq!(usage["subject"], SUBJECT);
        assert!(usage["backend"].is_null() && usage["model"].is_null());
        assert_eq!(usage["subject_kind"], "requirement", "{usage}");
        assert_eq!(usage["outcome"], "failed", "{usage}");
        assert_eq!(usage["evidence_written"], false, "{usage}");
        assert_eq!(
            usage["evidence_output"],
            if stdout { "stdout" } else { "file" }
        );
        assert!(usage["end_time_ms"].as_u64().is_some(), "{usage}");
    }
}

// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.usage_storage`
#[test]
fn usage_state_inside_the_project_is_refused_before_creating_it() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    let inside = fixture.project.join("state");
    for args in [vec!["author", SUBJECT], vec!["author", SUBJECT, "--stdout"]] {
        let output = fixture
            .command()
            .env("XDG_STATE_HOME", &inside)
            .env("LOCALAPPDATA", &inside)
            .args(&args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("authoring usage state must be outside the project repository"),
            "{stderr}"
        );
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(!inside.exists(), "state directory created inside project");
    }
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
}

// {test}`requirements.authoring.reporting.stability`
// {test}`requirements.authoring.reporting.verbose`
// {test}`requirements.authoring.reporting`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.persistence`
#[test]
// {test}`requirements.sdk.habeas.assessment_policy`
fn verbose_single_author_reports_only_false_rationale_without_source_inputs() {
    for (determination, flag) in [
        (false, "-v"),
        (false, "--verbose"),
        (true, "-v"),
        (false, ""),
    ] {
        let rationale = "REVIEW_RATIONALE_ONLY:\n\n- The captured test misses an interesting boundary.\n- Add an assertion for that boundary.";
        let server = Server::start(vec![reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":definition_result(json!(determination),rationale)}),
        )])]);
        let fixture = Fixture::new(&server.endpoint);
        common::coverage_setup(&fixture.project);
        let mut args = vec!["author", SUBJECT];
        if !flag.is_empty() {
            args.push(flag);
        }
        let output = fixture.run(&args);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(server.finish().len(), 1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.contains(&format!("{SUBJECT}: false")),
            !determination,
            "{stderr}"
        );
        assert_eq!(
            stderr.contains(rationale),
            !determination && !flag.is_empty(),
            "{stderr}"
        );
        assert!(!stdout.contains(rationale), "{stdout}");
        for text in [&stdout, &stderr] {
            assert!(!text.contains("SECRET_REQUIREMENT_TEXT"), "{text}");
            assert!(!text.contains("SECRET_DEFINITION_TEXT"), "{text}");
            assert!(!text.contains("pub fn ready()"), "{text}");
            assert!(!text.contains("fn ready_test() {}"), "{text}");
            assert!(!text.contains("— true"), "{text}");
            assert!(!text.contains(&format!("{SUBJECT}: true")), "{text}");
        }
        assert!(stdout.contains("Evidence:"), "{stdout}");
        assert!(stdout.contains("Usage:"), "{stdout}");
        let evidence: Value =
            serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(
            stderr.contains(evidence["rationale"].as_str().unwrap()),
            !determination && !flag.is_empty(),
            "{stderr}"
        );
        assert_eq!(evidence["determination"], determination);
        assert!(evidence["rationale"].as_str().unwrap().ends_with(rationale));
        let errors = habeas::validate_repository(&fixture.project)
            .unwrap()
            .errors;
        assert_eq!(
            errors
                .iter()
                .any(|error| error.contains("determination is false")),
            !determination,
            "{errors:?}"
        );
        if determination {
            assert!(errors.is_empty(), "{errors:?}");
        }
    }
}

// {test}`requirements.authoring.invocation.completion`
// {test}`requirements.authoring.persistence.outcomes`
// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.reporting.stability`
// {test}`requirements.authoring.reporting.stdout`
// {test}`requirements.authoring.reporting.verbose`
// {test}`requirements.authoring.submission.stdout`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.delivered_inputs`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.reporting`
// {test}`requirements.sdk.habeas.evidence_format`
// {test}`requirements.sdk.habeas.evidence_conversion.writes`
// {test}`requirements.ci.schema`
// {test}`requirements.sdk.habeas.evidence_conversion.legacy_freshness`
#[test]
// {test}`requirements.authoring.persistence.destination`
// {test}`requirements.authoring.submission`
fn stdout_emits_only_evidence_json_without_changing_project_files() {
    for (determination, kind, existing_evidence, verbose) in [
        (json!(true), "true", true, false),
        (json!(false), "false", true, false),
        (json!({"FIXME":["#125"]}), "FIXME", true, false),
        (json!(true), "true", false, false),
        (json!(false), "false", true, true),
        (json!(true), "true", true, true),
    ] {
        let rationale = "The supplied sources explain this judgment.";
        let server = Server::start(vec![reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":definition_result(json!(determination),rationale)}),
        )])]);
        let fixture = Fixture::new(&server.endpoint);
        if !existing_evidence {
            fs::remove_dir_all(fixture.project.join("evidence")).unwrap();
        }
        fn tree(path: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
            let mut result = Vec::new();
            if path.is_dir() {
                for entry in fs::read_dir(path).unwrap() {
                    result.extend(tree(&entry.unwrap().path()));
                }
            } else if path.exists() {
                result.push((path.to_owned(), fs::read(path).unwrap()));
            }
            result.sort();
            result
        }
        let project_before = tree(&fixture.project);
        let mut args = vec!["author-evidence", SUBJECT, "--stdout"];
        if verbose {
            args.push("--verbose");
        }
        let output = fixture.run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(server.finish().len(), 1);
        let evidence: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.stdout.ends_with(b"\n"));
        assert_eq!(tree(&fixture.project), project_before);
        assert!(evidence["criteria"].get("structural").is_some());
        assert!(evidence["criteria"].get("behavioral").is_some());
        assert_eq!(evidence["requirement"], REQUIREMENT);
        assert_eq!(evidence["determination"], determination);
        assert!(evidence["rationale"].as_str().unwrap().ends_with(rationale));
        let inputs = evidence["inputs"].as_array().unwrap();
        assert!(inputs.iter().any(|input| input["requirements"] == SUBJECT));
        assert!(
            inputs
                .iter()
                .any(|input| input["definition"] == "terms.readiness")
        );
        assert!(
            inputs
                .iter()
                .any(|input| input["file"] == "src/lib.rs" && input["item"].is_string())
        );
        // The record has exactly the schema's fields, and outline inputs carry
        // only their file, selector, and hash, never source text.
        let keys = |value: &Value| {
            let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(&evidence)
                .into_iter()
                .filter(|key| key != "corrections")
                .collect::<Vec<_>>(),
            [
                "criteria",
                "dependencies",
                "determination",
                "format_version",
                "inputs",
                "rationale",
                "references",
                "requirement",
                "review_context",
                "review_version"
            ]
        );
        assert_eq!(evidence["format_version"], 2);
        assert_ne!(evidence["review_version"], "*");
        assert!(!evidence["review_version"].as_str().unwrap().is_empty());
        assert!(evidence["dependencies"].as_array().unwrap().len() >= inputs.len());
        for input in inputs.iter().filter(|input| input.get("item").is_some()) {
            assert_eq!(keys(input), ["file", "hash", "item"], "{input}");
        }
        if existing_evidence {
            assert_eq!(
                fs::read_to_string(&fixture.evidence).unwrap(),
                fixture.original
            );
        } else {
            assert!(!fixture.project.join("evidence").exists());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("{SUBJECT}: ollama / {MODEL}")),
            "{stderr}"
        );
        assert!(!stderr.contains("— true"), "{stderr}");
        assert!(!stderr.contains(&format!("{SUBJECT}: true")), "{stderr}");
        assert_eq!(
            stderr.contains(&format!("{SUBJECT}: false")),
            kind == "false",
            "{stderr}"
        );
        if kind == "FIXME" {
            assert!(stderr.contains("— FIXME"), "{stderr}");
        }
        assert_eq!(
            stderr.contains(rationale),
            verbose && kind == "false",
            "{stderr}"
        );
        assert!(!stderr.contains("SECRET_REQUIREMENT_TEXT"), "{stderr}");
        assert!(!stderr.contains("SECRET_DEFINITION_TEXT"), "{stderr}");
        assert!(stderr.contains("Evidence: stdout\n"));
        let usage_path = stderr
            .lines()
            .find_map(|line| line.strip_prefix("Usage: "))
            .expect("stderr reports usage location");
        let reported_usage: Value = serde_json::from_slice(&fs::read(usage_path).unwrap()).unwrap();
        let usage = fixture.usage();
        assert_eq!(reported_usage, usage);
        assert_eq!(usage["outcome"], "completed");
        assert_eq!(usage["determination"], kind);
        assert_eq!(usage["evidence_output"], "stdout");
        assert_eq!(usage["evidence_written"], true);
    }
}

// {test}`requirements.authoring.line_numbers.resubmission`
#[test]
fn keeping_a_rejected_rationale_waits_for_search_and_preserves_the_original_verdict() {
    let original = "The condition is tested at src/lib.rs:4.";
    let server = Server::start(vec![
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":original}}),
        )]),
        reply(vec![call(
            "search",
            "search_text",
            json!({"pattern":"absent marker"}),
        )]),
        json!({"__keep_rationale":true}),
        json!({"__finish_search":0}),
        json!({"__keep_rationale":true}),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    assert_eq!(requests.len(), 5);
    assert!(
        requests[3].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("finish_search")
    );
    let record = common::subject_record(&fixture.evidence);
    assert_eq!(record["determination"], true);
    assert_eq!(
        record["criteria"]["behavioral"]["output"]["rationale"],
        original
    );
    let correction = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["content"]
        .as_str()
        .unwrap();
    let uuid = correction
        .split_whitespace()
        .find(|s| uuid::Uuid::parse_str(s).is_ok())
        .unwrap();
    assert!(!record.to_string().contains(uuid));
}

// {test}`requirements.authoring.provider_backoff`
// {test}`requirements.authoring.provider_backoff.accounting`
// {test}`requirements.authoring.concurrency.failures`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.usage_requests.failures`
#[test]
// {test}`requirements.configuration.serialization`
// {test}`requirements.authoring.usage_inputs`
fn a_successful_retry_reports_partial_token_measurements() {
    let mut accepted = reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":{"status":"success","rationale":"The tests check readiness."}}),
    )]);
    accepted.as_object_mut().unwrap().remove("eval_count");
    let server = Server::start(vec![
        json!({"__http_status":503,"error":"unavailable"}),
        accepted,
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let path = fixture.config.join("habeas/config.toml");
    let before = fs::read(&path).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    let opening = requests[0].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|m| m["content"].as_str()?.split_once("# Mandatory inputs"))
        .unwrap()
        .1
        .trim_start();
    let count = serde_json::Deserializer::from_str(opening)
        .into_iter::<Vec<Value>>()
        .next()
        .unwrap()
        .unwrap()
        .len();
    assert_eq!(fs::read(path).unwrap(), before);
    let log = fixture.usage();
    let stats = &log["provider_usage"];
    assert_eq!(stats["prepared_inputs"], count + 3);
    assert_eq!(stats["delivered_inputs"], count + 3);
    assert_eq!(stats["attempts"], 3);
    assert_eq!(stats["failed_attempts"], 1);
    assert_eq!(stats["retries"], 1);
    assert_eq!(
        stats["input_tokens"],
        json!({"reported":11,"missing_attempts":1})
    );
    assert_eq!(
        stats["output_tokens"],
        json!({"reported":0,"missing_attempts":2})
    );
    assert!(log["elapsed_ms"].as_u64().unwrap() > 0);
}

// {test}`requirements.authoring.provider_backoff.accounting`
// {test}`requirements.authoring.concurrency.failures`
// {test}`requirements.authoring.usage_inputs`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.usage_requests.failures`
// {test}`requirements.authoring.provider_backoff`
#[test]
fn terminal_provider_failure_retains_the_retry_and_undelivered_inputs() {
    let server = Server::start(vec![
        json!({"__http_status":503,"error":"unavailable"}),
        json!({"__http_status":400,"error":"invalid request"}),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(!output.status.success());
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body, requests[1].body);
    let log = fixture.usage();
    let stats = &log["provider_usage"];
    assert_eq!(log["outcome"], "failed");
    assert!(log["elapsed_ms"].as_u64().unwrap() > 0);
    assert_eq!(stats["attempts"], 3);
    assert_eq!(stats["failed_attempts"], 2);
    assert_eq!(stats["retries"], 1);
    assert_eq!(stats["input_tokens"]["missing_attempts"], 2);
    assert!(stats["prepared_inputs"].as_u64().unwrap() > 0);
    assert_eq!(stats["delivered_inputs"], 3);
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.sdk.graph.agent-harness.submission.acceptance`
#[test]
fn outstanding_search_preserves_the_prior_missing_submission_reminder() {
    let server = Server::start(vec![
        reply(vec![]),
        reply(vec![call(
            "search",
            "search_text",
            json!({"pattern":"absent"}),
        )]),
        reply(vec![
            call(
                "submit",
                "submit_result",
                json!({"result":{"status":"success","rationale":"Complete."}}),
            ),
            call("unexecuted", "read_node", json!({"path":"extra.txt"})),
        ]),
        reply(vec![]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("model must invoke submit_result exactly once, even after a reminder; 0 submissions received"), "{output:?}");
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[3].body["messages"].as_array().unwrap().iter().any(
            |m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("finish_search")
        )
    );
    assert!(
        fixture.usage()["provider_usage"]["tools"]
            .get("read_node")
            .is_none()
    );
}

// {test}`requirements.authoring.configuration`
#[test]
fn either_existing_configuration_file_can_omit_its_authoring_section() {
    for user_has_profile in [true, false] {
        let server = Server::start(vec![reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"The tests cover the requirement."}}),
        )])]);
        let fixture = Fixture::new(&server.endpoint);
        let user_file = fixture.config.join("habeas/config.toml");
        let workspace = fixture.project.join("habeas.toml");
        if user_has_profile {
            fs::write(&workspace, "version = 1\n").unwrap();
        } else {
            fs::copy(&user_file, &workspace).unwrap();
            fs::write(&user_file, "version = 1\n").unwrap();
        }
        let output = fixture.run(&["author", SUBJECT]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(server.finish()[0].body["model"], MODEL);
    }
}

// {test}`requirements.definitions.dependencies`
#[test]
fn optional_reviewed_terms_must_be_read_before_accepting_the_answer() {
    let submit = || {
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"Ready."}}),
        )])
    };
    let server = Server::start(vec![
        reply(vec![call(
            "related",
            "read_node",
            json!({"data":{"Requirement":"requirements.related"}}),
        )]),
        submit(),
        reply(vec![call(
            "first",
            "read_node",
            json!({"data":{"Definition":"terms.first"}}),
        )]),
        submit(),
        reply(vec![call(
            "second",
            "read_node",
            json!({"data":{"Definition":"terms.second"}}),
        )]),
        submit(),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let append = |file: &str, text: String| {
        let path = fixture.project.join(file);
        let mut book = fs::read_to_string(&path).unwrap();
        book.push_str(&text);
        fs::write(path, book).unwrap();
    };
    append(
        "md/requirements.md",
        format!("\n:::{{req}} related\nUse {{term}}`terms.first`.\n:::\n"),
    );
    for (name, next) in [("first", "second"), ("second", "first")] {
        append(
            "md/terms.md",
            format!(
                "\n:::{{definition}} {name}\n:phrase: {name}\n\nConsult {{term}}`terms.{next}`.\n:::\n"
            ),
        );
    }
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    for (round, names) in [(2, vec!["first", "second"]), (4, vec!["second"])] {
        let correction = requests[round].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap();
        for name in ["first", "second"] {
            assert_eq!(
                correction.contains(&format!("terms.{name}")),
                names.contains(&name),
                "{correction}"
            );
        }
    }
    let evidence: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    for name in ["first", "second"] {
        assert_eq!(
            evidence["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| i["definition"] == format!("terms.{name}"))
                .count(),
            1
        );
    }
}

// {test}`requirements.authoring.delivered_inputs`
#[test]
// {test}`requirements.authoring.no_line_numbers`
fn optional_requirement_and_example_reads_preserve_the_complete_declarations() {
    let names = [
        ("related", "req", "A related requirement."),
        (
            "illustration",
            "example",
            "An illustrative example. {cite}`requirements.related`",
        ),
    ];
    let server = Server::start(vec![
        reply(
            names
                .iter()
                .map(|(name, _, _)| {
                    call(
                        name,
                        "read_node",
                        json!({"data":{"Requirement":format!("requirements.{name}")}}),
                    )
                })
                .collect(),
        ),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"Both declarations support the assessment."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let chapter = fixture.project.join("md/requirements.md");
    let mut book = fs::read_to_string(&chapter).unwrap();
    let mut expected = Vec::new();
    for (name, kind, body) in names {
        let declaration = format!(":::{{{kind}}} {name}\n{body}\n:::");
        book.push_str(&format!("\n{declaration}\n"));
        let id = format!("requirements.{name}");
        expected.push(json!({"requirements":id, "matches":[id], "text":declaration.lines().collect::<Vec<_>>() }));
    }
    fs::write(&chapter, &book).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    let responses = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 2);
    for response in responses {
        let body: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
        assert!(
            body.get("line").is_none()
                && body.get("line_start").is_none()
                && body.get("line_end").is_none()
        );
    }
    let opening = prompt_text(&requests[0].body);
    assert!(names.iter().all(|(_, _, body)| !opening.contains(body)));
    let record: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    for input in expected {
        assert!(
            record["inputs"].as_array().unwrap().contains(&input),
            "{record}"
        );
    }
    fs::write(
        chapter,
        book.replace("An illustrative example.", "An edited example."),
    )
    .unwrap();
    let findings = habeas::validate_repository(&fixture.project)
        .unwrap()
        .errors;
    assert!(
        findings
            .iter()
            .any(|e| e.contains(SUBJECT) && e.contains("requirements.illustration")),
        "{findings:?}"
    );
}

// {test}`requirements.authoring.usage_inputs`
#[test]
fn each_edge_result_counts_once_and_a_failed_lookup_only_charges_tool_usage() {
    let edges = || {
        call(
            "edges",
            "outgoing_edges",
            json!({"data":{"Requirement":SUBJECT},"label":"Implements"}),
        )
    };
    let server = Server::start(vec![
        reply(vec![
            edges(),
            edges(),
            call("bad", "lookup_requirements", json!({"selection":"[bad]"})),
        ]),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"The tests cover the subject."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    let opening = requests[0].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|m| m["content"].as_str()?.split_once("# Mandatory inputs"))
        .unwrap()
        .1
        .trim_start();
    let count = serde_json::Deserializer::from_str(opening)
        .into_iter::<Vec<Value>>()
        .next()
        .unwrap()
        .unwrap()
        .len();
    let replies: Vec<_> = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0], replies[1]);
    assert!(replies[0].contains("targets"));
    assert!(replies[2].contains("invalid definition glob"));
    let stats = &fixture.usage()["provider_usage"];
    assert_eq!(stats["prepared_inputs"], count + 3 + 2);
    assert_eq!(stats["delivered_inputs"], count + 3 + 2);
    assert_eq!(
        stats["tools"]["outgoing_edges"],
        json!({"calls":2,"result_bytes":replies[0].len()+replies[1].len()})
    );
    assert_eq!(
        stats["tools"]["lookup_requirements"],
        json!({"calls":1,"result_bytes":replies[2].len()})
    );
}

// {test}`requirements.authoring.site_prompt`
#[test]
fn site_review_requires_one_submission_after_a_reminder() {
    let result = json!({"result":{"applies":true,"determination":true,"rationale":"The checker reports problems."}});
    for calls in [
        vec![],
        vec![
            call("first", "submit_result", result.clone()),
            call("second", "submit_result", result.clone()),
        ],
    ] {
        let server = Server::start(vec![reply(calls.clone()), reply(calls)]);
        let fixture = Fixture::new(&server.endpoint);
        fs::write(fixture.project.join("md/requirements.md"), "::::{req} rule\nEach checker MUST report problems.\n\n:::{sites} checkers\n```yaml\nlanguage: rust\npaths: [src]\nrule: { kind: function_item }\nmatch: ['fn check() {}']\nno_match: ['struct X;']\n```\n:::\n::::\n").unwrap();
        fs::write(fixture.project.join("src/lib.rs"), "fn check() {}\n").unwrap();
        let output = fixture.run(&["author", "sites:requirements.rule/src/lib.rs#fn[check]"]);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("even after a reminder"),
            "{output:?}"
        );
        assert_eq!(server.finish().len(), 2);
        assert!(
            !fixture
                .project
                .join("evidence/sites/requirements.rule/src/lib.rs/fn[check].json")
                .exists()
        );
    }
}

// {test}`requirements.authoring.search_accounting.helper_freshness`
// {test}`requirements.authoring.finish_search.inputs`
// {test}`requirements.authoring.delivered_inputs`
#[test]
fn relying_on_a_helper_excerpt_makes_edits_to_that_helper_stale() {
    let (sender, receiver) = std::sync::mpsc::channel::<(PathBuf, String)>();
    let mut attempt = 0;
    let server = Server::start_with(
        vec![
            reply(vec![
                call(
                    "search",
                    "search_text",
                    json!({"path":"src/lib.rs", "pattern":"assert_eq!", "window_bytes":0}),
                ),
                call(
                    "explicit",
                    "read_node",
                    json!({"path":"src/lib.rs","location":"fn[read_me]"}),
                ),
            ]),
            json!({"__finish_search":0,"use_first":true}),
            reply(vec![call(
                "submit",
                "submit_result",
                json!({"result":{"status":"success","rationale":"The helper checks refusal."}}),
            )]),
        ],
        move || {
            attempt += 1;
            if attempt == 2 {
                let (path, edited) = receiver.recv().unwrap();
                fs::write(path, edited).unwrap();
            }
        },
    );
    let fixture = Fixture::new(&server.endpoint);
    let file = fixture.project.join("src/lib.rs");
    let source = fs::read_to_string(&file).unwrap().replace(
        "fn ready_test() {}",
        "fn ready_test() { assert_refusal(); }\nfn assert_refusal() { assert_eq!(1, 1); }\nfn unselected() { assert_eq!(2, 2); }\nfn read_me() { original(); }",
    );
    fs::write(&file, &source).unwrap();
    let expected =
        |selector| habeas::outline_input(&fixture.project, "src/lib.rs", selector).unwrap();
    let selected = expected("fn[assert_refusal]");
    let read = expected("fn[read_me]");
    sender
        .send((
            file.clone(),
            source
                .replace("assert_eq!(1, 1);", "updated();")
                .replace("original();", "changed();"),
        ))
        .unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.finish().len(), 3);
    let evidence: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    let inputs = evidence["inputs"].as_array().unwrap();
    assert!(
        inputs.contains(&selected) && inputs.contains(&read),
        "{inputs:?}"
    );
    assert!(!inputs.iter().any(|input| input["item"] == "fn[unselected]"));
    let errors = || {
        habeas::validate_repository(&fixture.project)
            .unwrap()
            .errors
            .into_iter()
            .filter(|e| e.contains(&format!("evidence/{SUBJECT}.json")))
            .collect::<Vec<_>>()
    };

    assert!(
        errors()
            .iter()
            .any(|e| e.contains("fn[assert_refusal]") && e.contains("changed"))
    );
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.sdk.graph.search.recovery`
// {test}`requirements.authoring.submission`
#[test]
fn submission_reports_every_open_search_until_the_last_page_is_finished() {
    let submit = || {
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"Ready."}}),
        )])
    };
    let server = Server::start(vec![
        reply(vec![
            call("one", "search_text", json!({"pattern":"needle"})),
            call("two", "search_text", json!({"pattern":"no_match_12345"})),
        ]),
        submit(),
        json!({"__finish_search":0}),
        submit(),
        json!({"__finish_search":1}),
        submit(),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    let searches: Vec<Value> = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| serde_json::from_str(m["content"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[1]["matches"], json!([]));
    let error = |i: usize| {
        requests[i].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap()
    };
    let ids = [&searches[0], &searches[1]].map(|p| p["search_id"].as_str().unwrap());
    assert!(ids.iter().all(|id| error(2).contains(id)));
    assert!(!error(4).contains(ids[0]) && error(4).contains(ids[1]));
    assert_eq!(fixture.usage()["outcome"], "completed");
}

// {test}`requirements.authoring.file_discovery_usage`
// {test}`requirements.authoring.usage_inputs`
#[test]
fn listing_charges_result_bytes_while_only_the_explicit_read_adds_an_input() {
    let mut counts = Vec::new();
    for step in 0..=2 {
        let mut replies = Vec::new();
        if step >= 1 {
            replies.push(reply(vec![call("list", "list_sources", json!({}))]));
        }
        if step == 2 {
            replies.push(reply(vec![call(
                "read",
                "read_node",
                json!({"path":"extra.txt"}),
            )]));
        }
        replies.push(reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"Ready."}}),
        )]));
        let server = Server::start(replies);
        let fixture = Fixture::new(&server.endpoint);
        let output = fixture.run(&["author", SUBJECT]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.finish();
        let stats = &fixture.usage()["provider_usage"];
        if step >= 1 {
            let listing = requests[1].body["messages"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["content"]
                .as_str()
                .unwrap();
            assert!(listing.contains("src/lib.rs"));
            assert_eq!(
                stats["tools"]["list_sources"],
                json!({"calls":1,"result_bytes":listing.len()})
            );
        }
        let evidence: Value =
            serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        let expected = habeas::outline_input(&fixture.project, "extra.txt", "").unwrap();
        assert_eq!(
            evidence["inputs"].as_array().unwrap().contains(&expected),
            step == 2
        );
        counts.push((
            stats["prepared_inputs"].as_u64().unwrap(),
            stats["delivered_inputs"].as_u64().unwrap(),
        ));
    }
    assert_eq!(counts[1], counts[0]);
    assert_eq!(counts[2], (counts[0].0 + 1, counts[0].1 + 1));
}

// {test}`requirements.authoring.usage_inputs`
#[test]
fn paged_reads_and_searches_charge_only_the_delivered_pages_and_excerpts() {
    let submit = call(
        "submit",
        "submit_result",
        json!({"result":{"status":"success","rationale":"Ready."}}),
    );
    let skipped = call("skipped", "list_sources", json!({}));
    let server = Server::start(vec![
        reply(vec![call(
            "read",
            "read_node",
            json!({"path":"src/long.rs","location":"fn[long]"}),
        )]),
        json!({"__next_page":true}),
        reply(vec![call(
            "search",
            "search_structure",
            json!({"language":"rust","rule":{"rule":{"pattern":"café()"}}}),
        )]),
        json!({"__next_page":true}),
        json!({"__finish_search":0}),
        json!({"__finish_search":1}),
        reply(vec![submit, skipped]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(
        fixture.project.join("src/long.rs"),
        format!("fn long() {{ let _ = \"{}\"; }}\n", "é".repeat(12000)),
    )
    .unwrap();
    let functions: String = (0..160)
        .map(|i| format!("fn check_{i}() {{ café(); }}\n"))
        .collect();
    fs::write(fixture.project.join("src/checks.rs"), functions).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    let mandatory = requests[0].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|m| m["content"].as_str()?.split_once("# Mandatory inputs"))
        .unwrap()
        .1
        .trim_start();
    let mandatory = serde_json::Deserializer::from_str(mandatory)
        .into_iter::<Vec<Value>>()
        .next()
        .unwrap()
        .unwrap()
        .len();
    let pages: Vec<_> = requests[1..=4]
        .iter()
        .map(|r| {
            r.body["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert!(pages.iter().all(|text| text.len() > text.chars().count()));
    let mut inputs = 3 + mandatory + 2; // one input for each read page
    for page in &pages[2..] {
        let search: Value = serde_json::from_str(page).unwrap();
        let matches = search["matches"].as_array().unwrap();
        assert!(!matches.is_empty());
        inputs += matches.len();
    }
    let stats = &fixture.usage()["provider_usage"];
    assert_eq!(stats["prepared_inputs"], inputs);
    assert_eq!(stats["delivered_inputs"], inputs);
    assert_eq!(
        stats["tools"]["read_node"],
        json!({"calls":1,"result_bytes":pages[0].len()})
    );
    assert_eq!(
        stats["tools"]["search_structure"],
        json!({"calls":1,"result_bytes":pages[2].len()})
    );
    assert_eq!(
        stats["tools"]["get_next_page"],
        json!({"calls":2,"result_bytes":pages[1].len()+pages[3].len()})
    );
    assert!(
        stats["tools"].get("list_sources").is_none(),
        "skipped call charged: {stats}"
    );
}

// {test}`requirements.authoring.submission.searches.line_numbers`
// {test}`requirements.authoring.line_numbers.rejection`
#[test]
fn outstanding_search_preserves_the_rationale_correction_attempt() {
    let submit = |rationale| {
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result": {"status":"success","rationale":rationale}}),
        )])
    };
    let cited = "See src/lib.rs:42 for the assertion.";
    let server = Server::start(vec![
        reply(vec![call(
            "search",
            "search_text",
            json!({"pattern":"needle"}),
        )]),
        submit(cited),
        json!({"__finish_search":0}),
        submit(cited),
        submit("The test checks the required outcome."),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    let last_tool_response = |index: usize| {
        requests[index].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap()
    };
    assert!(last_tool_response(2).contains("finish_search"));
    assert!(last_tool_response(4).contains("the rationale cites line numbers"));
    let message = last_tool_response(4);
    let guidance = approved_text("judgment_rules", 0)
        .split_once("- Give a source location")
        .unwrap()
        .1
        .split("\n- ")
        .next()
        .unwrap();
    assert!(
        message.contains(guidance) && message.contains("src/lib.rs:42"),
        "{message}"
    );
    assert!(
        message
            .split_whitespace()
            .any(|word| uuid::Uuid::parse_str(word).is_ok())
    );
    let usage = fixture.usage();
    assert_eq!(usage["determination"], "true");
    assert_eq!(usage["provider_usage"]["attempts"], 6);
    assert_eq!(
        usage["provider_usage"]["tools"]["submit_result"]["calls"],
        4
    );
}

// {test}`requirements.authoring.usage_storage.destination`
// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.submission.rationale`
// {test}`requirements.sdk.habeas.assessment_policy`
// {test}`requirements.sdk.graph.agent-harness.submission_count`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.usage_storage`
#[test]
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.line_numbers.rejection`
// {test}`requirements.authoring.corrections.rationale`
fn missing_duplicate_and_invalid_submissions_preserve_existing_evidence() {
    let valid = json!({"status":"success","rationale":"The reviewed sources support the subject."});
    for calls in [
        vec![],
        vec![call("extra", "submit_result", json!({"result":valid,"extra":true}))],
        vec![
            call("one", "submit_result", json!({"result":valid})),
            call("two", "submit_result", json!({"result":valid})),
        ],
        vec![
            call(
                "citing",
                "submit_result",
                json!({"result":{"status":"success","rationale":"See src/lib.rs:17."}}),
            ),
            call("second", "submit_result", json!({"result":valid})),
        ],
        vec![call(
            "malformed",
            "submit_result",
            json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"","rationale":"See src/lib.rs:17."}]}}),
        )],
        vec![call(
            "bad",
            "submit_result",
            json!({"result":{"status":"success","rationale":""}}),
        )],
        vec![call(
            "empty",
            "submit_result",
            json!({"result":{"status":"acknowledged_gap","entries":[],"rationale":"No gap identified."}}),
        )],
    ].into_iter().chain([
        json!({"status":"failed"}),
        json!({"status":"failed","corrections":[]}),
        json!({"status": "failed", "corrections": [{"kind": "manual", "rationale": "", "instruction": "Exercise the boundary."}]}),
        json!({"status": "failed", "corrections": [{"kind": "manual", "instruction": "Check readiness.", "rationale": "A boundary is missing."}, {"kind": "manual", "rationale": "", "instruction": "Exercise the boundary."}]}),
        json!({"status": "failed", "corrections": [{"kind": "manual", "rationale": "  ", "instruction": "Exercise the boundary."}]}),
        json!({"status": "failed", "corrections": [{"kind": "manual", "instruction": "Check readiness.", "rationale": "A boundary is missing."}, {"kind": "manual", "rationale": "  ", "instruction": "Exercise the boundary."}]}),
        json!({"status": "failed", "corrections": [{"kind": "add_reference", "rationale": "", "role": "test", "file": "src/lib.rs", "selector": "fn[ready_test]"}]}),
        json!({"status": "failed", "corrections": [{"kind": "manual", "instruction": "Check readiness.", "rationale": "A boundary is missing."}, {"kind": "add_reference", "rationale": "", "role": "test", "file": "src/lib.rs", "selector": "fn[ready_test]"}]}),
        json!({"status": "failed", "corrections": [{"kind": "add_reference", "rationale": "  ", "role": "test", "file": "src/lib.rs", "selector": "fn[ready_test]"}]}),
        json!({"status": "failed", "corrections": [{"kind": "manual", "instruction": "Check readiness.", "rationale": "A boundary is missing."}, {"kind": "add_reference", "rationale": "  ", "role": "test", "file": "src/lib.rs", "selector": "fn[ready_test]"}]}),
        json!({"result":{"status":"success","rationale":"Double wrapper."}}),
        json!({"status":"success","rationale":"  "}),
        json!({"status":"acknowledged_gap","entries":["One acknowledged gap."],"rationale":""}),
        json!({"status":"acknowledged_gap","entries":["One acknowledged gap."],"rationale":"  "}),
        json!({"status":"acknowledged_gap","entries":["  "],"rationale":"An acknowledged gap."}),
    ].map(|result| vec![call("blank", "submit_result", json!({"result": result}))])) {
        for stdout in [false, true] {
            let mut turns = vec![reply(calls.clone())];
            if calls.len() == 1 {
                // A malformed verdict gets another turn. End the fixture with a provider failure.
                turns.push(json!({"__http_status":400,"error":"end of fixture"}));
            } else {
                turns.push(reply(calls.clone()));
            }
            let count = turns.len();
            let server = Server::start(turns);
            let fixture = Fixture::new(&server.endpoint);
            let mut args = vec!["author-evidence", SUBJECT];
            if stdout {
                args.push("--stdout");
            }
            let output = fixture.run(&args);
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert_eq!(server.finish().len(), count);
            if calls.is_empty() {
                assert!(String::from_utf8_lossy(&output.stderr).contains("even after a reminder"));
            }
            assert_eq!(
                fs::read_to_string(&fixture.evidence).unwrap(),
                fixture.original
            );
            let usage = fixture.usage();
            assert_eq!(usage["outcome"], "failed");
            assert_eq!(
                usage["evidence_output"],
                if stdout { "stdout" } else { "file" }
            );
            assert_eq!(usage["evidence_written"], false);
            // A response without a submission is reminded once.
            assert_eq!(
                usage["provider_usage"]["attempts"],
                count + 1
            );
            assert!(usage["determination"].is_null());
        }
    }
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.sdk.graph.agent-harness.submission_count`
#[test]
fn the_agent_can_submit_after_the_missing_submission_reminder() {
    let server = Server::start(vec![
        reply(vec![]),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"The test exercises the requirement."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    let reminder = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(reminder["role"], "user");
    assert!(
        reminder["content"]
            .as_str()
            .unwrap()
            .contains("invoke submit_result exactly once")
    );
    let evidence: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    assert_eq!(evidence["determination"], true);
}

// {test}`requirements.configuration.loading`
#[test]
fn ordinary_repository_validation_is_independent_of_the_user_file() {
    const CHILD: &str = "HABEAS_FIXTURE_VALIDATE_WITH_INVALID_USER_FILE";
    if std::env::var_os(CHILD).is_some() {
        let report = habeas::validate_repository(std::path::Path::new(".")).unwrap();
        assert!(
            report.errors.iter().all(|e| !e.contains("config.toml")),
            "{:?}",
            report.errors
        );
        println!("fixture validation findings {:?}", report.errors);
        return;
    }
    let fixture = Fixture::new("http://127.0.0.1:1");
    let validate = || {
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ordinary_repository_validation_is_independent_of_the_user_file",
                "--nocapture",
            ])
            .current_dir(&fixture.project)
            .env(CHILD, "1")
            .env("XDG_CONFIG_HOME", &fixture.config)
            .env("APPDATA", &fixture.config)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        String::from_utf8(result.stdout)
            .unwrap()
            .lines()
            .find(|s| s.starts_with("fixture validation findings"))
            .unwrap()
            .to_owned()
    };
    let user_file = fixture.config.join("habeas/config.toml");
    fs::remove_file(&user_file).unwrap();
    let absent = validate();
    fs::write(&user_file, "[broken syntax").unwrap();
    assert_eq!(validate(), absent);
}

// {test}`requirements.authoring.deterministic_validation`
// {test}`requirements.configuration.loading`
// {test}`requirements.sdk.habeas.evidence_conversion.writes`
#[test]
fn ordinary_status_ignores_invalid_user_authoring_configuration() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    fs::write(
        fixture.config.join("habeas/config.toml"),
        "this is not TOML [",
    )
    .unwrap();
    let output = fixture.run(&["status", SUBJECT, "--all"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(SUBJECT));
    assert!(!fixture.state.exists());
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
}

// {test}`requirements.authoring.deterministic_validation`
// {test}`requirements.authoring.configuration`
// {test}`requirements.sdk.habeas.evidence_conversion.writes`
// {test}`requirements.sdk.habeas.assessment_policy`
#[test]
fn missing_or_stale_evidence_fails_validation_without_contacting_the_provider() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let changed = format!(":::{{req}} ready\n{REQUIREMENT} Changed.\n:::\n");
    let config_path = fixture.config.join("habeas/config.toml");
    let configured = fs::read_to_string(&config_path).unwrap();
    for config in [&configured[..], "version = 1\n"] {
        fs::write(&config_path, config).unwrap();
        for (case, expected) in [("missing", "missing for requirement"), ("stale", "changed")] {
            if case == "missing" {
                fs::remove_file(&fixture.evidence).unwrap();
            } else {
                fs::write(&fixture.evidence, &fixture.original).unwrap();
                fs::write(fixture.project.join("md/requirements.md"), &changed).unwrap();
            }
            let report = habeas::validate_repository(&fixture.project).unwrap();
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.contains(SUBJECT) && error.contains(expected)),
                "{case}: {:?}",
                report.errors
            );
            // Status and book rendering need no authoring credentials.
            let status = fixture
                .command()
                .env_remove("HABEAS_TEST_MODEL_KEY")
                .args(["status", "--all"])
                .output()
                .unwrap();
            assert!(status.status.success(), "{case}: {status:?}");
            assert!(
                String::from_utf8_lossy(&status.stdout).contains(SUBJECT),
                "{case}: {status:?}"
            );

            let mut book = mdbook_preprocessor::book::Book::new();
            book.push_item(mdbook_preprocessor::book::Chapter::new(
                "Requirements",
                fs::read_to_string(fixture.project.join("md/requirements.md")).unwrap(),
                "requirements.md",
                Vec::new(),
            ));
            let context = mdbook_preprocessor::PreprocessorContext::new(
                fixture.project.clone(),
                mdbook_preprocessor::config::Config::default(),
                "html".to_owned(),
            );
            let mut render = fixture
                .command()
                .env_remove("HABEAS_TEST_MODEL_KEY")
                .arg("mdbook")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            serde_json::to_writer(render.stdin.take().unwrap(), &(&context, &book)).unwrap();
            let rendered = render.wait_with_output().unwrap();
            assert!(rendered.status.success(), "{case}: {rendered:?}");
            let rendered: Value = serde_json::from_slice(&rendered.stdout).unwrap();
            assert!(rendered.to_string().contains(SUBJECT), "{case}");
        }
    }
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "validation, status, or rendering contacted the provider"
    );
    assert!(!fixture.state.exists(), "no authoring usage was recorded");
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original,
        "validation did not author evidence"
    );
}

// {test}`requirements.authoring.configuration_precedence.bedrock`
// {test}`requirements.authoring.provider`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.rig_configuration_mapping`
// {test}`requirements.authoring.configuration_precedence`
// {test}`requirements.authoring.initial_prompt`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.configuration_storage`
// {test}`requirements.authoring.source_tools`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.delivered_inputs`
// {test}`requirements.authoring.output_limit`
#[test]
fn bedrock_cli_uses_selected_profile_region_and_converse_tools() {
    for (typed, explicit_profile, explicit_region) in [
        (false, true, true),
        (true, true, true),
        (false, true, false),
        (false, false, true),
    ] {
        let mut read_call = json!({"toolUseId":"bedrock-read","name":"read_node",
        "input":{"path":"extra.txt","location":"line@36a3bca8a276"}});
        let mut submit_call = json!({"toolUseId":"bedrock-submit","name":"submit_result",
        "input":{"result":{"status":"success","rationale":"The supplied sources support the subject."}}});
        if typed {
            read_call["type"] = json!("tool_use");
            submit_call["type"] = json!("tool_use");
        }
        let first_message = json!({"role":"assistant","content":[
            {"text":"Reading source."},{"toolUse":read_call}
        ]});
        let server = Server::start(vec![
            json!({
                "output":{"message":first_message.clone()},
                "stopReason":"tool_use",
                "usage":{"inputTokens":19,"outputTokens":5,"totalTokens":24},
                "metrics":{"latencyMs":1}
            }),
            json!({
                "output":{"message":{"role":"assistant","content":[{"toolUse":submit_call}]}},
                "stopReason":"tool_use",
                "usage":{"inputTokens":19,"outputTokens":5,"totalTokens":24},
                "metrics":{"latencyMs":1}
            }),
        ]);
        let fixture = Fixture::new(&server.endpoint);
        let credentials = fixture.temp.path().join("aws-credentials");
        let aws_config = fixture.temp.path().join("aws-config");
        fs::write(&credentials, "[default]\naws_access_key_id = WRONG_DEFAULT_ACCESS_KEY\naws_secret_access_key = wrong-default-secret\n[habeas-test]\naws_access_key_id = FAKE_PROFILE_ACCESS_KEY\naws_secret_access_key = fake-profile-secret-for-local-test-only\n").unwrap();
        fs::write(&aws_config, "[profile habeas-test]\nregion = eu-west-1\n").unwrap();
        fs::write(fixture.config.join("habeas/config.toml"), "version = 1\n[authoring]\ndefault = 'cloud'\n[authoring.configs.cloud]\npolicy = 'once'\nbackend = 'bedrock'\nmodel = 'fixture-bedrock-model'\naws_profile = 'habeas-test'\nregion = 'us-west-2'\n[authoring.configs.cloud.options]\ntemperature = 0.25\nmaxTokens = 321\ntopP = 0.75\nstopSequences = ['END']\ntop_k = 12\n").unwrap();
        let profile_path = fixture.config.join("habeas/config.toml");
        let mut profile_text = fs::read_to_string(&profile_path).unwrap();
        if !explicit_profile {
            profile_text = profile_text.replace("aws_profile = 'habeas-test'\n", "");
        }
        if !explicit_region {
            profile_text = profile_text.replace("region = 'us-west-2'\n", "");
        }
        fs::write(profile_path, profile_text).unwrap();
        let mut command = fixture.command();
        for key in [
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_SECURITY_TOKEN",
            "AWS_PROFILE",
            "AWS_DEFAULT_PROFILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "AWS_ENDPOINT_URL",
            "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
            "AWS_BEARER_TOKEN_BEDROCK",
        ] {
            command.env_remove(key);
        }
        let output = command
            .env("AWS_PROFILE", "default")
            .env("AWS_REGION", "us-east-2")
            .env("AWS_CONFIG_FILE", aws_config)
            .env("AWS_SHARED_CREDENTIALS_FILE", credentials)
            .env("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", &server.endpoint)
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .args(["author-evidence", SUBJECT])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].body["messages"][1], first_message);
        let result = &requests[1].body["messages"][2]["content"][0]["toolResult"];
        assert_eq!(result["toolUseId"], "bedrock-read");
        let delivered = result["content"][0]["text"].as_str().unwrap();
        assert!(delivered.contains("extra.txt") && delivered.contains("SECRET_SOURCE_PAYLOAD"));
        assert!(
            requests[0]
                .headers
                .starts_with("POST /model/fixture-bedrock-model/converse HTTP/1.1\r\n")
        );
        assert!(requests[0].headers.contains(if explicit_profile {
            "Credential=FAKE_PROFILE_ACCESS_KEY/"
        } else {
            "Credential=WRONG_DEFAULT_ACCESS_KEY/"
        }));
        assert!(requests[0].headers.contains(if explicit_region {
            "/us-west-2/bedrock/aws4_request"
        } else {
            "/us-east-2/bedrock/aws4_request"
        }));
        assert_eq!(
            !requests[0].headers.contains("WRONG_DEFAULT_ACCESS_KEY"),
            explicit_profile
        );
        let body = &requests[0].body;
        assert_eq!(
            body["inferenceConfig"],
            json!({"temperature":0.25,"maxTokens":321,"topP":0.75,"stopSequences":["END"]})
        );
        // A configured maxTokens is used as given on every request.
        assert_eq!(requests[1].body["inferenceConfig"]["maxTokens"], 321);
        assert_eq!(body["additionalModelRequestFields"], json!({"top_k":12}));
        let prompt = prompt_text(body);
        assert!(
            prompt.contains("Assess only the requirement's observable behavioral obligations")
                && prompt.contains(REQUIREMENT)
        );
        let tool_specs = body["toolConfig"]["tools"].as_array().unwrap();
        for tool in tool_specs {
            let schema = &tool["toolSpec"]["inputSchema"]["json"];
            assert_eq!(schema["type"], "object");
            for unsupported in ["oneOf", "allOf", "anyOf"] {
                assert!(
                    schema.get(unsupported).is_none(),
                    "Bedrock rejects {unsupported} at the root of {}'s input schema",
                    tool["toolSpec"]["name"]
                );
            }
        }
        let read = tool_specs
            .iter()
            .find(|tool| tool["toolSpec"]["name"] == "read_node")
            .unwrap();
        for field in ["path", "location", "node", "data"] {
            assert!(
                read["toolSpec"]["inputSchema"]["json"]["properties"]
                    .get(field)
                    .is_some()
            );
        }
        let submit = tool_specs
            .iter()
            .find(|tool| tool["toolSpec"]["name"] == "submit_result")
            .unwrap();
        assert_eq!(
            submit["toolSpec"]["inputSchema"]["json"]["required"],
            json!(["result"])
        );
        assert!(submit["toolSpec"]["inputSchema"]["json"]["properties"]["result"].is_object());
        let mut tools = tool_specs
            .iter()
            .map(|tool| tool["toolSpec"]["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        tools.sort();
        assert_eq!(
            tools,
            [
                "finish_search",
                "get_next_page",
                "github",
                "list_sources",
                "lookup_requirements",
                "outgoing_edges",
                "outline_source",
                "read_node",
                "run_named_query",
                "search_structure",
                "search_text",
                "submit_result"
            ]
        );
        let evidence: Value =
            serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(evidence["determination"], true);
        assert!(
            evidence["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|input| input["file"] == "extra.txt")
                .collect::<Vec<_>>()
                == habeas::outline_inputs_for_lines(&fixture.project, "extra.txt", 6, 6)
                    .unwrap()
                    .iter()
                    .collect::<Vec<_>>()
        );
        let usage = fixture.usage();
        assert_eq!(usage["backend"], "bedrock");
        assert_eq!(usage["model"], "fixture-bedrock-model");
        assert_eq!(usage["provider_usage"]["input_tokens"]["reported"], 38);
        assert_eq!(usage["provider_usage"]["output_tokens"]["reported"], 10);
        assert_eq!(usage["provider_usage"]["attempts"], 3);
        assert_eq!(usage["provider_usage"]["tools"]["read_node"]["calls"], 1);
        assert_eq!(
            usage["provider_usage"]["tools"]["submit_result"]["calls"],
            2
        );
        assert_eq!(usage["outcome"], "completed");
    }
}

/// Runs one Bedrock assessment that reads a file and then submits, against
/// model `model`, returning the two request bodies and the usage record.
// {cite}`habeas:util`
fn bedrock_run(model: &str) -> (Vec<Value>, Value) {
    let (output, bodies, usage) = bedrock_exchange(
        model,
        vec![
            json!({
                "output":{"message":{"role":"assistant","content":[
                    {"reasoningContent":{"reasoningText":{"text":"Read the extra source.","signature":"sig"}}},
                    {"toolUse":
                    {"toolUseId":"read","name":"read_node","input":{"path":"extra.txt","location":"line@36a3bca8a276"}}}]}},
                "stopReason":"tool_use",
                "usage":{"inputTokens":7,"outputTokens":5,"totalTokens":1012,
                    "cacheReadInputTokens":0,"cacheWriteInputTokens":1000},
                "metrics":{"latencyMs":1}
            }),
            json!({
                "output":{"message":{"role":"assistant","content":[{"toolUse":
                    {"toolUseId":"submit","name":"submit_result","input":
                        {"result":{"status":"success","rationale":"The supplied sources support the subject."}}}}]}},
                "stopReason":"tool_use",
                "usage":{"inputTokens":9,"outputTokens":5,"totalTokens":1214,
                    "cacheReadInputTokens":1000,"cacheWriteInputTokens":200},
                "metrics":{"latencyMs":1}
            }),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (bodies, usage)
}

/// Runs one Bedrock assessment against model `model` whose endpoint answers
/// with `responses` in turn, returning the command output, the request
/// bodies, and the usage record.
// {cite}`habeas:util`
fn bedrock_exchange(model: &str, responses: Vec<Value>) -> (Output, Vec<Value>, Value) {
    bedrock_exchange_with_limit(model, responses, None)
}

// {cite}`habeas:util`
fn bedrock_exchange_with_limit(
    model: &str,
    responses: Vec<Value>,
    max_tokens: Option<u64>,
) -> (Output, Vec<Value>, Value) {
    let server = Server::start(responses);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(
        fixture.config.join("habeas/config.toml"),
        format!("version = 1\n[authoring]\ndefault = 'cloud'\n[authoring.configs.cloud]\npolicy = 'once'\nbackend = 'bedrock'\nmodel = '{model}'\nregion = 'us-west-2'\n"),
    )
    .unwrap();
    if let Some(limit) = max_tokens {
        let path = fixture.config.join("habeas/config.toml");
        fs::write(
            &path,
            format!(
                "{}[authoring.configs.cloud.options]\nmaxTokens = {limit}\n",
                fs::read_to_string(&path).unwrap()
            ),
        )
        .unwrap();
    }
    let mut command = fixture.command();
    for key in [
        "AWS_SESSION_TOKEN",
        "AWS_SECURITY_TOKEN",
        "AWS_PROFILE",
        "AWS_DEFAULT_PROFILE",
        "AWS_ENDPOINT_URL",
        "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
        "AWS_BEARER_TOKEN_BEDROCK",
    ] {
        command.env_remove(key);
    }
    let output = command
        .env("AWS_CONFIG_FILE", fixture.temp.path().join("no-aws-config"))
        .env(
            "AWS_SHARED_CREDENTIALS_FILE",
            fixture.temp.path().join("no-aws-credentials"),
        )
        .env("AWS_ACCESS_KEY_ID", "FAKE_ACCESS_KEY")
        .env("AWS_SECRET_ACCESS_KEY", "fake-secret")
        .env("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", &server.endpoint)
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .args(["author", SUBJECT])
        .output()
        .unwrap();
    let bodies = server
        .finish()
        .into_iter()
        .map(|request| request.body)
        .collect();
    (output, bodies, fixture.usage())
}

/// Removes every `cachePoint` block from a Converse request body.
// {cite}`habeas:util`
fn without_cache_points(body: &Value) -> Value {
    let mut body = body.clone();
    let strip = |blocks: &mut Value| {
        if let Some(blocks) = blocks.as_array_mut() {
            blocks.retain(|block| block.get("cachePoint").is_none());
        }
    };
    strip(&mut body["system"]);
    for message in body["messages"].as_array_mut().unwrap() {
        strip(&mut message["content"]);
    }
    body
}

// {test}`requirements.authoring.cache_checkpoints`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.prompt_parts`
#[test]
fn claude_requests_carry_cache_checkpoints_and_record_cache_usage() {
    let checkpoint = json!({"cachePoint":{"type":"default"}});
    let (cached, usage) = bedrock_run("us.anthropic.claude-sonnet-4-5-20250929-v1:0");
    assert_eq!(cached.len(), 2);
    for body in &cached {
        // One checkpoint follows the system prompt...
        let system = body["system"].as_array().unwrap();
        assert_eq!(system.len(), 2, "{body}");
        assert!(system[0]["text"].as_str().unwrap().starts_with("# Task"));
        assert_eq!(system[1], checkpoint);
        // ...and one ends the last message, and there are no others.
        let messages = body["messages"].as_array().unwrap();
        let last = messages.last().unwrap()["content"].as_array().unwrap();
        assert_eq!(last.last().unwrap(), &checkpoint, "{body}");
        assert_eq!(body.to_string().matches("cachePoint").count(), 2, "{body}");
    }
    assert_eq!(cached[1]["messages"].as_array().unwrap().len(), 3);
    // The second request follows a reasoning turn and still ends in a
    // checkpoint.
    assert!(
        cached[1]["messages"][1]
            .to_string()
            .contains("reasoningContent")
    );
    // The checkpoints change nothing else: a model without caching gets the
    // same request without them.
    let (plain, _) = bedrock_run("fixture-uncached-model");
    assert!(!plain[0].to_string().contains("cachePoint"));
    for (cached, plain) in cached.iter().zip(&plain) {
        assert_eq!(&without_cache_points(cached), plain);
    }
    // Cache reads and writes are recorded per request and in total.

    assert_eq!(
        usage["provider_usage"]["cached_input_tokens"]["reported"],
        1000
    );
    assert_eq!(
        usage["provider_usage"]["cache_creation_input_tokens"]["reported"],
        1200
    );
}

// {test}`requirements.authoring.cache_checkpoints`
#[test]
fn bedrock_continues_when_the_model_refuses_a_checkpoint_after_reasoning() {
    for model in ["us.amazon.nova-pro-v1:0", "us.anthropic.claude-unlisted"] {
        let (bodies, _) = bedrock_run(model);
        assert_eq!(bodies.len(), 2, "{model}");
        assert_eq!(bodies[0]["messages"].as_array().unwrap().len(), 1);
        assert_eq!(bodies[0]["messages"][0]["role"], "user");
        assert!(bodies[0].to_string().contains("cachePoint"), "{model}");
        let follow_up = &bodies[1];
        assert_eq!(follow_up["system"], bodies[0]["system"], "{model}");
        assert!(
            follow_up["system"].to_string().contains("cachePoint"),
            "{model}"
        );
        assert!(
            follow_up["messages"][1]
                .to_string()
                .contains("reasoningContent"),
            "{model}"
        );
        assert!(
            follow_up["messages"][2].to_string().contains("toolResult"),
            "{model}"
        );
        assert!(
            !follow_up["messages"].to_string().contains("cachePoint"),
            "{model}"
        );
    }
}

// {test}`requirements.authoring.output_limit`
#[test]
fn bedrock_requests_without_max_tokens_ask_for_at_most_16k_output_tokens() {
    for model in [
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "fixture-uncached-model",
    ] {
        let (bodies, usage) = bedrock_run(model);
        assert_eq!(usage["outcome"], "completed");
        assert_eq!(bodies.len(), 2);
        for body in &bodies {
            assert_eq!(
                body["inferenceConfig"],
                json!({"maxTokens":16384}),
                "{body}"
            );
            assert!(body.get("additionalModelRequestFields").is_none(), "{body}");
        }
    }
}

/// A Converse response that stopped at the output limit partway through a
/// submission whose rationale was cut off.
// {cite}`habeas:util`
fn cut_off_submission(id: &str) -> Value {
    json!({
        "output":{"message":{"role":"assistant","content":[
            {"text":"Submitting."},
            {"toolUse":{"toolUseId":id,"name":"submit_result","input":{"result":{"determination":true}}}}
        ]}},
        "stopReason":"max_tokens",
        "usage":{"inputTokens":7,"outputTokens":16384,"totalTokens":16391},
        "metrics":{"latencyMs":1}
    })
}

/// The user message Habeas sends after a response cut off at 16,384 tokens.
const LIMIT_NOTE: &str = "The response was cut off at 16384 tokens. Continue with a shorter response and finish with submit_result.";

// {test}`requirements.authoring.output_limit`
#[test]
fn a_configured_bedrock_limit_controls_requests_and_the_continuation_note() {
    let mut cut_off = cut_off_submission("cut");
    cut_off["usage"] = json!({"inputTokens":7,"outputTokens":321,"totalTokens":328});
    let (output, bodies, usage) = bedrock_exchange_with_limit(
        "fixture-uncached-model",
        vec![
            cut_off,
            json!({
                "output":{"message":{"role":"assistant","content":[{"toolUse":
                    {"toolUseId":"submit","name":"submit_result","input":
                        {"result":{"status":"success","rationale":"Short."}}}}]}},
                "stopReason":"tool_use",
                "usage":{"inputTokens":9,"outputTokens":5,"totalTokens":14},
                "metrics":{"latencyMs":1}
            }),
        ],
        Some(321),
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(bodies.len(), 2);
    for body in &bodies {
        assert_eq!(body["inferenceConfig"]["maxTokens"], 321);
    }
    let note = bodies[1]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(
        note["content"][1]["text"],
        LIMIT_NOTE.replace("16384", "321")
    );
    assert_eq!(usage["provider_usage"]["attempts"], 3);
    assert_eq!(usage["outcome"], "completed");
}

// {test}`requirements.authoring.output_limit`
// {test}`requirements.authoring.submission`
#[test]
fn a_response_cut_off_at_the_output_limit_is_continued_once() {
    let mut cut_off = cut_off_submission("cut");
    cut_off["output"]["message"]["content"].as_array_mut().unwrap().push(
        json!({"toolUse":{"toolUseId":"read-cut","name":"read_node","input":{"file":"src/lib.rs"}}}),
    );
    let (output, bodies, usage) = bedrock_exchange(
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        vec![
            cut_off,
            json!({
                "output":{"message":{"role":"assistant","content":[{"toolUse":
                    {"toolUseId":"submit","name":"submit_result","input":
                        {"result":{"status":"success","rationale":"Short."}}}}]}},
                "stopReason":"tool_use",
                "usage":{"inputTokens":9,"outputTokens":5,"totalTokens":14},
                "metrics":{"latencyMs":1}
            }),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies: Vec<_> = bodies.iter().map(without_cache_points).collect();
    assert_eq!(bodies.len(), 2);
    // The same conversation continues: the cut-off turn as sent, then one
    // user message answering its incomplete call and carrying the note.
    let first = bodies[0]["messages"].as_array().unwrap();
    let second = bodies[1]["messages"].as_array().unwrap();
    assert_eq!(second.len(), first.len() + 2);
    assert_eq!(&second[..first.len()], first.as_slice());
    let cut = &second[first.len()];
    assert_eq!(cut["role"], "assistant");
    assert_eq!(cut["content"][1]["toolUse"]["toolUseId"], "cut");
    let note = &second[first.len() + 1];
    assert_eq!(note["role"], "user");
    let content = note["content"].as_array().unwrap();
    assert_eq!(content.len(), 3, "{note}");
    assert_eq!(content[0]["toolResult"]["toolUseId"], "cut");
    assert_eq!(content[0]["toolResult"]["status"], "error");
    assert!(
        content[0]["toolResult"].to_string().contains("not run"),
        "{note}"
    );
    assert_eq!(content[1]["toolResult"]["toolUseId"], "read-cut");
    assert_eq!(content[1]["toolResult"]["status"], "error");
    assert!(
        content[1]["toolResult"].to_string().contains("not run"),
        "{note}"
    );
    assert_eq!(content[2]["text"], LIMIT_NOTE);
    // Both requests are recorded, and the cut-off call never ran.
    assert_eq!(usage["provider_usage"]["attempts"], 3);

    assert_eq!(
        usage["provider_usage"]["tools"]["submit_result"]["calls"],
        2
    );

    assert_eq!(usage["outcome"], "completed");
}

// {test}`requirements.authoring.output_limit`
#[test]
fn a_second_response_at_the_output_limit_fails_the_assessment() {
    let (output, bodies, usage) = bedrock_exchange(
        "fixture-uncached-model",
        vec![cut_off_submission("cut"), cut_off_submission("again")],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("incomplete"), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("1 authored"));
    assert_eq!(bodies.len(), 2);
    let last = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(last["content"][1]["text"], LIMIT_NOTE);
    assert_eq!(usage["provider_usage"]["attempts"], 3);

    assert_eq!(usage["outcome"], "failed");
}

// {test}`requirements.authoring.output_limit`
#[test]
fn a_context_window_overflow_fails_without_a_continuation() {
    let mut overflow = cut_off_submission("overflow");
    overflow["stopReason"] = json!("model_context_window_exceeded");
    let (output, bodies, usage) = bedrock_exchange("fixture-uncached-model", vec![overflow]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("context window"), "{stderr}");
    assert_eq!(bodies.len(), 1);
    assert_eq!(usage["provider_usage"]["attempts"], 2);
    assert_eq!(usage["outcome"], "failed");
}

/// An Ollama reply that stopped at the output limit partway through a
/// submission.
// {cite}`habeas:util`
fn ollama_cut_off_reply() -> Value {
    let mut cut = reply(vec![call(
        "cut",
        "submit_result",
        json!({"result":{"determination":true}}),
    )]);
    cut["done_reason"] = json!("length");
    cut
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.output_limit`
#[test]
fn a_stop_at_an_output_limit_that_is_not_known_fails_the_assessment() {
    // The fixture's Ollama configuration sets no `num_predict`, so the
    // limit the response reached is not known.
    let server = Server::start(vec![ollama_cut_off_reply()]);
    let fixture = Fixture::new(&server.endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("incomplete") && stderr.contains("does not set"),
        "{stderr}"
    );
    assert_eq!(server.finish().len(), 1);
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
    let usage = fixture.usage();
    assert_eq!(usage["provider_usage"]["attempts"], 2);
    assert_eq!(usage["outcome"], "failed");
}

// {test}`requirements.authoring.output_limit`
#[test]
fn a_configured_ollama_num_predict_is_the_known_output_limit() {
    let server = Server::start(vec![
        ollama_cut_off_reply(),
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"Short."}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let config_path = fixture.config.join("habeas/config.toml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(&config_path, format!("{config}num_predict = 512\n")).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    let last = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(last.contains("cut off at 512 tokens"), "{last}");
    assert_eq!(fixture.usage()["outcome"], "completed");
}

// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.usage_storage`
#[test]
fn failed_evidence_write_keeps_the_accepted_judgment_in_usage() {
    let fixture = Fixture::new("http://unconfigured");
    let evidence_path = fixture.evidence.clone();
    let server = Server::start_with(
        vec![reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"acknowledged_gap","entries":["#125"],"rationale":"The source documents the remaining gap."
            }}),
        )])],
        move || {
            fs::remove_file(&evidence_path).unwrap();
            fs::create_dir(&evidence_path).unwrap();
        },
    );
    let config_path = fixture.config.join("habeas/config.toml");
    let config = fs::read_to_string(&config_path)
        .unwrap()
        .replace("http://unconfigured", &server.endpoint);
    fs::write(config_path, config).unwrap();
    let output = fixture.run(&["author-evidence", SUBJECT]);
    assert!(!output.status.success());
    assert_eq!(server.finish().len(), 1);
    assert!(fixture.evidence.is_dir());
    let usage = fixture.usage();
    assert_eq!(usage["outcome"], "failed");
    assert_eq!(usage["determination"], "FIXME");
    assert_eq!(usage["evidence_written"], false);
    assert_eq!(usage["provider_usage"]["attempts"], 2);
}

/// Answers one request with an HTTP error status and returns its JSON body.
// {cite}`habeas:util`
fn reject_once(status: &'static str, body: &'static str) -> (String, JoinHandle<Value>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let thread = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    });
    (endpoint, thread)
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.configuration_storage`
#[test]
fn provider_rejection_of_inference_options_is_reported() {
    let (endpoint, server) = reject_once(
        "400 Bad Request",
        r#"{"error":"PROVIDER_REJECTED_OPTION num_ctx"}"#,
    );
    let fixture = Fixture::new(&endpoint);
    let output = fixture.run(&["author", SUBJECT]);
    assert!(!output.status.success());
    let body = server.join().unwrap();
    // The configured options were passed through to the provider unchanged.
    assert_eq!(body["options"]["num_ctx"], 4096);
    assert_eq!(body["options"]["temperature"], 0.25);
    assert_eq!(body["model"], MODEL);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("PROVIDER_REJECTED_OPTION"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
    assert_eq!(fixture.usage()["outcome"], "failed");

    // Rig-side rejection of a Bedrock option is reported before any request.
    let fixture = Fixture::new("http://unused");
    fs::write(
        fixture.config.join("habeas/config.toml"),
        "version = 1\n[authoring]\ndefault = 'cloud'\n[authoring.configs.cloud]\npolicy = 'once'\nbackend = 'bedrock'\nmodel = 'm'\nregion = 'us-west-2'\n[authoring.configs.cloud.options]\ntemperature = 'hot'\n",
    )
    .unwrap();
    let output = fixture
        .command()
        .env("AWS_ACCESS_KEY_ID", "FAKE")
        .env("AWS_SECRET_ACCESS_KEY", "fake")
        .env("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", "http://127.0.0.1:9")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .args(["author", SUBJECT])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Bedrock options.temperature must be a number"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
}

/// Returns the first request's prompt and sorted tool definitions, removing
/// only the provider-specific envelopes around each definition.
// {test}`requirements.authoring.prompt_parts`
fn prompt_and_tools(body: &Value) -> (String, Vec<(String, String, Value)>) {
    let tools = body
        .get("toolConfig")
        .map_or(&body["tools"], |config| &config["tools"]);
    let mut tools = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            let spec = tool
                .get("toolSpec")
                .or_else(|| tool.get("function"))
                .unwrap_or(tool);
            let parameters = spec
                .get("inputSchema")
                .map_or(&spec["parameters"], |schema| &schema["json"]);
            (
                spec["name"].as_str().unwrap().to_owned(),
                spec["description"].as_str().unwrap().to_owned(),
                parameters.clone(),
            )
        })
        .collect::<Vec<_>>();
    tools.sort_by(|left, right| left.0.cmp(&right.0));
    (prompt_text(body), tools)
}

// {test}`requirements.authoring.configuration_precedence.bedrock`
// {test}`requirements.authoring.configuration_precedence.openai`
// {test}`requirements.authoring.rig_configuration_mapping`
// {test}`requirements.authoring.provider`
// {test}`requirements.authoring.configuration_precedence`
#[test]
fn all_adapters_preserve_prompt_tools_and_evidence_with_default_connections() {
    let submit =
        json!({"status":"success","rationale":"The supplied sources support the subject."});

    // Ollama with no authentication configured sends no credential.
    let server = Server::start(vec![reply(vec![call(
        "submit",
        "submit_result",
        json!({"result":submit.clone()}),
    )])]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(
        fixture.config.join("habeas/config.toml"),
        format!(
            "version = 1\n[authoring]\ndefault = 'local'\n[authoring.configs.local]\npolicy = 'once'\nbackend = 'ollama'\nmodel = '{MODEL}'\nendpoint = '{}'\n",
            server.endpoint
        ),
    )
    .unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert!(
        !requests[0]
            .headers
            .to_ascii_lowercase()
            .contains("authorization:")
    );
    assert_eq!(requests[0].body["model"], MODEL);
    let ollama = prompt_and_tools(&requests[0].body);
    let ollama_evidence = common::subject_record(&fixture.evidence);

    // Bedrock without a profile or region uses the SDK default chain.
    let server = Server::start(vec![json!({
        "output":{"message":{"role":"assistant","content":[{"toolUse":
            {"toolUseId":"submit","name":"submit_result","input":{"result":submit.clone()}}}]}},
        "stopReason":"tool_use",
        "usage":{"inputTokens":1,"outputTokens":1,"totalTokens":2},
        "metrics":{"latencyMs":1}
    })]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(
        fixture.config.join("habeas/config.toml"),
        "version = 1\n[authoring]\ndefault = 'cloud'\n[authoring.configs.cloud]\npolicy = 'once'\nbackend = 'bedrock'\nmodel = 'default-chain-model'\n",
    )
    .unwrap();
    let mut command = fixture.command();
    for key in [
        "AWS_SESSION_TOKEN",
        "AWS_SECURITY_TOKEN",
        "AWS_PROFILE",
        "AWS_DEFAULT_PROFILE",
        "AWS_DEFAULT_REGION",
        "AWS_ENDPOINT_URL",
        "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
        "AWS_BEARER_TOKEN_BEDROCK",
    ] {
        command.env_remove(key);
    }
    let output = command
        .env("AWS_CONFIG_FILE", fixture.temp.path().join("no-aws-config"))
        .env(
            "AWS_SHARED_CREDENTIALS_FILE",
            fixture.temp.path().join("no-aws-credentials"),
        )
        .env("AWS_ACCESS_KEY_ID", "DEFAULT_CHAIN_ACCESS_KEY")
        .env("AWS_SECRET_ACCESS_KEY", "default-chain-secret")
        .env("AWS_REGION", "ap-south-1")
        .env("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", &server.endpoint)
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .args(["author", SUBJECT])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    let headers = &requests[0].headers;
    assert!(headers.starts_with("POST /model/default-chain-model/converse HTTP/1.1\r\n"));
    assert!(headers.contains("Credential=DEFAULT_CHAIN_ACCESS_KEY/"));
    assert!(headers.contains("/ap-south-1/bedrock/aws4_request"));
    let bedrock = prompt_and_tools(&requests[0].body);

    let bedrock_evidence = common::subject_record(&fixture.evidence);

    // OpenAI uses its default credential environment variable.
    let server = Server::start(vec![json!({
        "id":"resp_submit", "object":"response", "status":"completed",
        "model":"fixture-openai", "output":[{
            "type":"function_call", "id":"fc_submit", "call_id":"submit",
            "name":"submit_result", "arguments":json!({"result":submit}).to_string(), "status":"completed"
        }],
        "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}
    })]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(
        fixture.config.join("habeas/config.toml"),
        format!("version = 1\n[authoring]\ndefault = 'api'\n[authoring.configs.api]\npolicy = 'once'\nbackend = 'openai'\nmodel = 'fixture-openai'\nendpoint = '{}'\n", server.endpoint),
    ).unwrap();
    let output = fixture
        .command()
        .env("OPENAI_API_KEY", AUTH)
        .args(["author", SUBJECT])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .headers
            .starts_with("POST /responses HTTP/1.1\r\n")
    );
    assert!(requests[0].headers.contains(&format!("Bearer {AUTH}")));
    assert_eq!(requests[0].body["model"], "fixture-openai");
    let openai = prompt_and_tools(&requests[0].body);
    let openai_evidence = common::subject_record(&fixture.evidence);

    // Identical projects and submissions must preserve both request semantics
    // and the entire evidence document, including inputs and reference hashes.
    assert_eq!(ollama, bedrock);
    assert_eq!(ollama, openai);
    assert_eq!(ollama.1.len(), 12);
    assert_eq!(ollama_evidence["requirement"], REQUIREMENT);
    assert_eq!(ollama_evidence["determination"], true);
    assert_eq!(
        ollama_evidence["criteria"]["behavioral"]["output"]["rationale"],
        submit["rationale"]
    );
    assert_eq!(ollama_evidence, bedrock_evidence);
    assert_eq!(ollama_evidence, openai_evidence);
}

/// Asserts that authoring failed before or while recording usage history and
/// did not report a recorded success.
// {cite}`habeas:util`
fn assert_unrecorded_failure(output: &Output, expected: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stdout}{stderr}");
    assert!(stderr.contains(expected), "{stderr}");
    assert!(!stdout.contains("Usage:"), "{stdout}");
    assert!(!stdout.contains("1 authored"), "{stdout}");
}

// {test}`requirements.configuration.user_location`
#[test]
fn authoring_uses_the_same_user_config_path_in_different_projects() {
    let server = Server::start(Vec::new());
    let first = Fixture::new(&server.endpoint);
    let second = Fixture::new(&server.endpoint);
    let path = first.config.join("habeas/config.toml");
    fs::write(&path, "invalid toml = [").unwrap();
    fs::write(second.project.join("habeas.toml"), "version = 1\n").unwrap();
    for fixture in [&first, &second] {
        let mut command = fixture.command();
        command
            .env("XDG_CONFIG_HOME", &first.config)
            .env("APPDATA", &first.config)
            .args(["author", SUBJECT]);
        let result = command.output().unwrap();
        assert_unrecorded_failure(&result, path.to_str().unwrap());
        let result = command
            .env_remove("HOME")
            .env_remove("APPDATA")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();
        assert_unrecorded_failure(&result, if cfg!(windows) { "APPDATA" } else { "HOME" });
    }
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.configuration.state_location`
#[cfg(unix)]
#[test]
fn undeterminable_unwritable_or_project_state_fails_before_a_model_request() {
    let server = Server::start(Vec::new());
    let fixture = Fixture::new(&server.endpoint);
    for args in [
        &["author", SUBJECT, "--config", "mock"][..],
        &["author", "--all", "--config", "mock"][..],
    ] {
        let output = fixture
            .command()
            .env_remove("XDG_STATE_HOME")
            .env_remove("HOME")
            .args(args)
            .output()
            .unwrap();
        assert_unrecorded_failure(&output, "cannot determine Habeas");

        let blocked = fixture.temp.path().join("state-file");
        fs::write(&blocked, "not a directory").unwrap();
        let output = fixture
            .command()
            .env("XDG_STATE_HOME", &blocked)
            .args(args)
            .output()
            .unwrap();
        assert_unrecorded_failure(&output, "cannot create authoring state directory");
        assert_eq!(fs::read_to_string(&blocked).unwrap(), "not a directory");

        let inside = fixture.project.join("state");
        let output = fixture
            .command()
            .env("XDG_STATE_HOME", &inside)
            .args(args)
            .output()
            .unwrap();
        assert_unrecorded_failure(&output, "must be outside the project repository");
        assert!(!inside.join("habeas/authoring").exists());
    }
    assert!(server.finish().is_empty());
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
}

// {test}`requirements.configuration.state_location`
#[cfg(unix)]
#[test]
fn state_reaching_the_project_through_a_symlink_is_refused() {
    let server = Server::start(Vec::new());
    let fixture = Fixture::new(&server.endpoint);
    // A state root that is itself a symlink into the project, and one whose
    // nearest existing ancestor is such a symlink.
    let alias = fixture.temp.path().join("state-alias");
    std::os::unix::fs::symlink(&fixture.project, &alias).unwrap();
    for state in [alias.clone(), alias.join("not/yet/created")] {
        let output = fixture
            .command()
            .env("XDG_STATE_HOME", &state)
            .args(["author", SUBJECT, "--config", "mock"])
            .output()
            .unwrap();
        assert_unrecorded_failure(&output, "must be outside the project repository");
        assert!(!fixture.project.join("habeas").exists());
        assert!(!fixture.project.join("not").exists());
    }
    assert!(server.finish().is_empty());
}

// {test}`requirements.configuration.state_location`
#[cfg(unix)]
#[test]
fn usage_write_failures_are_reported_without_claiming_recorded_history() {
    use std::os::unix::fs::PermissionsExt;
    for args in [&["author", SUBJECT][..], &["author", "--all"][..]] {
        let fixture = Fixture::new("http://unconfigured");
        let usage = fixture.state.join("habeas/authoring/usage");
        let server = Server::start_with(
            vec![reply(vec![call(
                "submit",
                "submit_result",
                json!({"result":{"status":"success","rationale":"The supplied sources support the subject."}}),
            )])],
            move || {
                for entry in fs::read_dir(&usage).unwrap() {
                    let path = entry.unwrap().path();
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
                }
            },
        );
        let config_path = fixture.config.join("habeas/config.toml");
        let config = fs::read_to_string(&config_path)
            .unwrap()
            .replace("http://unconfigured", &server.endpoint);
        fs::write(config_path, config).unwrap();
        let output = fixture.command().args(args).output().unwrap();
        assert_eq!(server.finish().len(), 1);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains("cannot record"), "{stderr}");
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("Usage:"),
            "{output:?}"
        );
    }
}

// {test}`requirements.authoring.configuration_precedence.credentials`
// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.configuration_precedence`
// {test}`requirements.authoring.credentials`
#[test]
fn missing_or_empty_api_key_env_fails_before_any_model_request() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let config_path = fixture.config.join("habeas/config.toml");
    let original_config = fs::read_to_string(&config_path).unwrap();
    for backend in ["ollama", "openai"] {
        fs::write(
            &config_path,
            original_config.replace("backend = 'ollama'", &format!("backend = '{backend}'")),
        )
        .unwrap();
        for value in [None, Some("")] {
            let mut command = fixture.command();
            match value {
                None => command.env_remove("HABEAS_TEST_MODEL_KEY"),
                Some(value) => command.env("HABEAS_TEST_MODEL_KEY", value),
            };
            let output = command.args(["author", SUBJECT]).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{value:?}: {stderr}");
            assert!(
                stderr.contains("HABEAS_TEST_MODEL_KEY"),
                "{value:?}: {stderr}"
            );
            assert!(
                matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
                "{value:?}: the model endpoint was contacted"
            );
            assert_eq!(
                fs::read_to_string(&fixture.evidence).unwrap(),
                fixture.original
            );
        }
    }
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.mandatory_inputs`
#[test]
fn unresolvable_mandatory_inputs_fail_before_any_model_request() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    // The subject's own declaration is a mandatory input that cannot be read.
    fs::write(fixture.project.join(".gitignore"), "md/requirements.md\n").unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("md/requirements.md"), "{stderr}");
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the model endpoint was contacted"
    );
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
}

/// The bundled skills, by name.
// {cite}`habeas:util`
const SKILLS: [&str; 5] = [
    "habeas",
    "habeas-requirements",
    "habeas-evidence",
    "habeas-bootstrap-requirements",
    "habeas-refactor",
];

/// The files of a bundled skill, by path relative to its directory: its
/// `SKILL.md` first, then every file under its `references/` directory.
// {cite}`habeas:util`
fn skill_files(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        "habeas" => &[
            ("SKILL.md", include_str!("../assets/skills/habeas/SKILL.md")),
            (
                "references/ci.md",
                include_str!("../assets/skills/habeas/references/ci.md"),
            ),
            (
                "references/distributed-requirements.md",
                include_str!("../assets/skills/habeas/references/distributed-requirements.md"),
            ),
            (
                "references/syntax-details.md",
                include_str!("../assets/skills/habeas/references/syntax-details.md"),
            ),
        ],
        "habeas-requirements" => &[
            (
                "SKILL.md",
                include_str!("../assets/skills/habeas-requirements/SKILL.md"),
            ),
            (
                "references/review-prompt.md",
                include_str!("../assets/skills/habeas-requirements/references/review-prompt.md"),
            ),
        ],
        "habeas-evidence" => &[
            (
                "SKILL.md",
                include_str!("../assets/skills/habeas-evidence/SKILL.md"),
            ),
            (
                "references/authoring-failures.md",
                include_str!("../assets/skills/habeas-evidence/references/authoring-failures.md"),
            ),
            (
                "references/fixme.md",
                include_str!("../assets/skills/habeas-evidence/references/fixme.md"),
            ),
            (
                "references/reviews.md",
                include_str!("../assets/skills/habeas-evidence/references/reviews.md"),
            ),
        ],
        "habeas-bootstrap-requirements" => &[(
            "SKILL.md",
            include_str!("../assets/skills/habeas-bootstrap-requirements/SKILL.md"),
        )],
        "habeas-refactor" => &[(
            "SKILL.md",
            include_str!("../assets/skills/habeas-refactor/SKILL.md"),
        )],
        _ => panic!("unknown skill {name}"),
    }
}

/// Text with line wrapping collapsed, so phrases can be matched across lines.
// {cite}`habeas:util`
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A bundled skill's raw `SKILL.md`.
// {cite}`habeas:util`
fn skill_md(name: &str) -> &'static str {
    skill_files(name)[0].1
}

/// One file of a bundled skill, raw.
// {cite}`habeas:util`
fn skill_file(name: &str, path: &str) -> &'static str {
    skill_files(name)
        .iter()
        .find(|(file, _)| *file == path)
        .unwrap_or_else(|| panic!("{name} has no {path}"))
        .1
}

/// A bundled skill: its `SKILL.md` together with its reference files,
/// collapsed.
// {cite}`habeas:util`
fn bundled_skill(name: &str) -> String {
    let files = skill_files(name)
        .iter()
        .map(|(_, text)| *text)
        .collect::<Vec<_>>();
    collapse(&files.join("\n"))
}

/// A bundled skill's front-matter description.
// {cite}`habeas:util`
fn description(name: &str) -> &'static str {
    skill_md(name)
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .unwrap_or_else(|| panic!("{name} has no description"))
}

/// The collapsed body of a Markdown section, from the line after `heading` to
/// the next heading of the same or a higher level outside a code fence.
// {cite}`habeas:util`
fn section(raw: &str, heading: &str) -> String {
    let level = heading.chars().take_while(|c| *c == '#').count();
    let mut lines = raw.lines().skip_while(|line| *line != heading);
    assert!(lines.next().is_some(), "no section {heading:?}");
    let mut fence: Option<usize> = None;
    let mut body = Vec::new();
    for line in lines {
        let ticks = line.trim_start().chars().take_while(|c| *c == '`').count();
        match fence {
            Some(open) if ticks >= open && line.trim().chars().all(|c| c == '`') => fence = None,
            Some(_) => {}
            None if ticks >= 3 => fence = Some(ticks),
            None => {
                let hashes = line.chars().take_while(|c| *c == '#').count();
                if hashes > 0 && hashes <= level && line[hashes..].starts_with(' ') {
                    break;
                }
            }
        }
        body.push(line);
    }
    collapse(&body.join("\n"))
}

/// The numbered steps of a bundled skill's "Workflow" section, each with its
/// number and collapsed text, including its indented continuation lines.
// {cite}`habeas:util`
fn workflow_steps(name: &str) -> Vec<(u32, String)> {
    let (_, rest) = skill_md(name)
        .split_once("\n## Workflow\n")
        .unwrap_or_else(|| panic!("{name} has no workflow"));
    let mut steps: Vec<(u32, Vec<&str>)> = Vec::new();
    let mut open = false;
    for line in rest.lines() {
        if line.starts_with("## ") {
            break;
        }
        let numbered = line
            .strip_prefix("- [ ] ")
            .and_then(|step| step.split_once(". "))
            .and_then(|(number, text)| Some((number.parse().ok()?, text)));
        if let Some((number, text)) = numbered {
            steps.push((number, vec![text]));
            open = true;
            continue;
        }
        if !line.is_empty() && !line.starts_with(' ') {
            open = false;
        }
        if open {
            steps.last_mut().unwrap().1.push(line);
        }
    }
    steps
        .into_iter()
        .map(|(number, lines)| (number, collapse(&lines.join("\n"))))
        .collect()
}

/// The text of one numbered workflow step.
// {cite}`habeas:util`
fn step(name: &str, number: u32) -> String {
    workflow_steps(name)
        .into_iter()
        .find(|(n, _)| *n == number)
        .unwrap_or_else(|| panic!("{name} has no step {number}"))
        .1
}

/// The number of the workflow step that contains `phrase`.
// {cite}`habeas:util`
fn step_of(name: &str, phrase: &str) -> u32 {
    workflow_steps(name)
        .into_iter()
        .find(|(_, text)| text.contains(phrase))
        .unwrap_or_else(|| panic!("no step of {name} contains {phrase:?}"))
        .0
}

// {cite}`habeas:util`
fn assert_text(label: &str, text: &str, phrases: &[&str]) {
    for phrase in phrases {
        assert!(text.contains(phrase), "{label} lacks {phrase:?}");
    }
}

/// Asserts that the text contains each phrase, each after the previous one.
// {cite}`habeas:util`
fn assert_text_in_order(label: &str, text: &str, phrases: &[&str]) {
    let mut from = 0;
    for phrase in phrases {
        let at = text[from..]
            .find(phrase)
            .unwrap_or_else(|| panic!("{label} lacks {phrase:?} after byte {from}"));
        from += at + phrase.len();
    }
}

// {cite}`habeas:util`
fn assert_phrases(name: &str, phrases: &[&str]) {
    assert_text(name, &bundled_skill(name), phrases);
}

// {cite}`habeas:util`
fn assert_in_order(name: &str, phrases: &[&str]) {
    assert_text_in_order(name, &bundled_skill(name), phrases);
}

/// Phrases that state part of a topic in full, by the skill that is its home.
// {cite}`habeas:util`
fn home_markers(home: &str) -> &'static [&'static str] {
    match home {
        "habeas" => &[
            "| Task | Skill |",
            "A selection is a full name or a glob in which `*` matches any characters",
            "Its full name is the chapter path relative to that directory",
            "Fence a reference to attach commentary",
            "`:::{violations} <name>` selects constructs likely to break it",
            "Each site-query match makes a site",
            "omit a leading `reqs/` and a trailing `/index` or `/README`",
            "silently defines nothing",
            "needs a longer outer fence such as `::::{req}`",
            "Profiles, reports, and captured source under the Cargo target directory",
            "Install prerequisites",
        ],
        "habeas-requirements" => &[
            "Write drafts from the request straight into the chapter",
            "For each group, start a read-only subagent",
            "**Gate:** no implementation or test code",
            "A *root* is an item that carries out part of a requirement",
            "## What the review checks",
            "# Requirement group review",
            "**Compound:** a requirement that lists several independent forms",
        ],
        "habeas-evidence" => &[
            "A judgment is one of three outcomes",
            "`habeas author --all` assesses every definition whose evidence is missing, stale, or invalid",
            "## Fixing findings",
            "Recorded reads track evidence freshness, without Git-history grace periods or unreferenced-item warnings",
            "A FIXME judgment, such as",
            "gets a citation review. For project requirements and examples it checks that",
            "For built-ins it checks their permitted forms and stated criteria",
            "A site the requirement does not apply to is judged true",
            "The goal is that independent assessments of the same subject reach the same determination",
            "describing the change relative to the prior commit rather than the drafts that led to it",
        ],
        "habeas-bootstrap-requirements" => &[
            "every first-party runnable test or test case",
            "## Proposing requirements",
            "Independent recount:",
        ],
        "habeas-refactor" => &[
            "`--map requirements.cli.check=requirements.core.check`",
            "`{impl}`, `{test}`, `{cite}`, `{fixme}`, and `{term}` references to a moved definition",
            "habeas refactor --dry-run",
            "`--map 'src/config.rs#fn[load]=src/config/load.rs#fn[load]'`",
            "\"Would leave ... unchanged\" lists records a mapping affects that fail a check",
        ],
        _ => panic!("unknown skill {home}"),
    }
}

/// Asserts that `home` states each of its markers and no other skill does.
// {cite}`habeas:util`
fn assert_home(home: &str) {
    assert_phrases(home, home_markers(home));
    for other in SKILLS.into_iter().filter(|other| *other != home) {
        let text = bundled_skill(other);
        for marker in home_markers(home) {
            assert!(
                !text.contains(marker),
                "{other} restates {home}'s {marker:?}"
            );
        }
    }
}

// {test}`requirements.cli.skill_structure`
#[test]
fn bundled_skills_are_five_skill_directories_each_home_to_its_topics() {
    // Symposium publishes every skill under assets/skills.
    let manifest: toml::Value =
        toml::from_str(include_str!("../Cargo.toml")).expect("Cargo.toml parses");
    let published = manifest["package"]["metadata"]["symposium"]["skills"]
        .as_array()
        .unwrap();
    assert!(
        published
            .iter()
            .any(|skill| skill["source"]["path"].as_str() == Some("assets/skills")),
        "{published:?}"
    );
    // A skill is its SKILL.md and the files under its references/ directory;
    // the files these tests read are exactly those.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/skills");
    let mut dirs = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    dirs.sort();
    let mut expected = SKILLS.map(String::from).to_vec();
    expected.sort();
    assert_eq!(dirs, expected);
    for name in SKILLS {
        assert!(
            skill_md(name).starts_with(&format!("---\nname: {name}\ndescription: ")),
            "{name} front matter"
        );
        let mut on_disk = vec!["SKILL.md".to_owned()];
        if let Ok(entries) = fs::read_dir(root.join(name).join("references")) {
            for entry in entries {
                let file = entry.unwrap().file_name().into_string().unwrap();
                on_disk.push(format!("references/{file}"));
            }
        }
        on_disk.sort();
        let mut listed = skill_files(name)
            .iter()
            .map(|(path, _)| path.to_string())
            .collect::<Vec<_>>();
        listed.sort();
        assert_eq!(on_disk, listed, "{name}");
    }
    // Each topic is stated in full in exactly one skill.
    for home in SKILLS {
        assert_home(home);
    }
}

// {test}`requirements.test-coverage.guidance`
// {test}`requirements.test-coverage.guidance.doctests`
// {test}`requirements.test-coverage.guidance.artifacts`
// {test}`requirements.test-coverage.check.guidance`
#[test]
fn bundled_skills_default_to_process_coverage_and_keep_artifacts_disposable() {
    for name in ["habeas", "habeas-evidence", "habeas-bootstrap-requirements"] {
        let text = bundled_skill(name)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if name == "habeas" {
            assert!(
                text.contains("are disposable build artifacts. Never stage or commit them to Git")
            );
        } else {
            assert!(text.to_lowercase().contains(
                "never stage or commit disposable coverage artifacts in the cargo target directory"
            ));
        }
        for required in [
            "`habeas coverage`",
            "`cargo nextest`",
            "focused runs",
            "`cargo test --doc --workspace`",
            "disposable",
            "Cargo target directory",
        ] {
            assert!(text.contains(required), "{name} omits {required}");
        }
        assert!(
            text.contains("by default") || text.contains("default to"),
            "{name}"
        );
        assert!(
            text.to_lowercase().contains("never stage or commit"),
            "{name}"
        );
        if name != "habeas" {
            assert!(text.contains("Follow the habeas skill's \"Testing and coverage artifacts\""));
        }
    }
    let home = bundled_skill("habeas");
    assert_text(
        "default coverage directive",
        &collapse(&home),
        &[
            "Use `habeas coverage` by default for every Rust unit and integration test run, including focused runs (`habeas coverage -- -E 'test(name)'`)",
            "The workflow uses `cargo nextest` for parallel process runs and retains independent process coverage",
            "Run doctests separately with `cargo test --doc --workspace`",
        ],
    );
    for name in ["habeas-evidence", "habeas-bootstrap-requirements"] {
        assert_text(
            name,
            &collapse(&bundled_skill(name)),
            &[
                "Follow the habeas skill's \"Testing and coverage artifacts\": default to `habeas coverage` for unit, integration and focused runs through `cargo nextest`",
                "run doctests separately with `cargo test --doc --workspace`",
            ],
        );
    }
    assert_text(
        "evidence check guidance",
        &collapse(&bundled_skill("habeas-evidence")),
        &[
            "Use `habeas test` for full verification after the changes.",
            "recommend the separate collection and check steps",
            "[CI example](../habeas/references/ci.md)",
            "collection alone does not enforce the policy",
        ],
    );
    assert_text(
        "bootstrap check guidance",
        &collapse(&bundled_skill("habeas-bootstrap-requirements")),
        &[
            "Run `habeas test` for full-workspace collection and post-suite coverage checking",
            "Recommend separate successful collection and `habeas coverage-check` steps in project CI",
            "[CI example](../habeas/references/ci.md)",
            "Collection alone does not enforce the coverage policy",
        ],
    );
    assert_text(
        "approved implementation SOP",
        &collapse(include_str!("../agent-sops/approved-implementation.sop.md")),
        &[
            "Use `cargo habeas coverage -- <nextest arguments>` for every Rust unit and integration test run, including focused or filtered runs",
            "It executes parallel processes through `cargo nextest` and retains coverage for each process",
            "Run doctests separately with `cargo test --doc --workspace`",
            "profiles, reports, and source snapshots under the Cargo target directory are disposable build output: never stage or commit them to Git",
            "`cargo habeas test` collects workspace coverage and then enforces the coverage policy",
            "Recommend separate collection and `habeas coverage-check` steps in project CI",
            "[CI example](../assets/skills/habeas/references/ci.md)",
            "Collection alone does not enforce the coverage policy",
        ],
    );
    for required in [
        "Profiles, reports, and captured source",
        "cargo install cargo-nextest --locked",
        "rustup component add llvm-tools-preview",
        "target/habeas/coverage/",
    ] {
        assert!(home.contains(required), "coverage home omits {required}");
    }
}

// {test}`requirements.test-coverage.setup.bootstrap`
#[test]
fn bootstrap_checks_and_repairs_coverage_setup_and_preserves_conflicts() {
    let text = bundled_skill("habeas-bootstrap-requirements");
    for required in [
        "Before bootstrapping evidence, check coverage readiness with `habeas status`",
        "saved `.config/nextest.toml` collector and default-profile rules",
        "Use `habeas setup` to establish or repair",
        "Report conflicting nextest settings for review",
        "preserve project-specific settings",
    ] {
        assert!(text.contains(required), "bootstrap omits {required}");
    }
}

// {test}`requirements.authoring.batch`
// {test}`requirements.cli.skill_structure.refer`
#[test]
// {test}`requirements.cli.distributed_guidance.bootstrap`
fn bundled_skills_refer_to_a_topic_home_instead_of_restating_it() {
    for (name, referrals) in [
        (
            "habeas",
            &[
                "the habeas-requirements skill says which to use",
                "the habeas-evidence skill's `references/fixme.md`",
                "(habeas-evidence, \"Rules\")",
            ][..],
        ),
        (
            "habeas-requirements",
            &[
                "The habeas skill has the directive and reference syntax",
                "use `{fixme}` as the habeas-evidence skill's `references/fixme.md` describes",
                "follow the habeas-evidence skill to author evidence",
                "follow its \"Disagreeing assessments\"",
                "is a habeas-refactor task",
            ][..],
        ),
        (
            "habeas-evidence",
            &[
                "\"What the review checks\" in the habeas-requirements skill",
                "\"Choosing references\" in the habeas-requirements skill",
                "goes through habeas-requirements steps 3 to 5",
                "(habeas-refactor)",
                "the habeas skill's `references/distributed-requirements.md`",
            ][..],
        ),
        (
            "habeas-bootstrap-requirements",
            &[
                "Read the habeas skill for directive syntax, and the habeas-requirements skill",
                "through habeas-requirements steps 3 to 5",
                "\"Choosing references\" in the habeas-requirements skill",
                "the habeas-evidence skill's `references/authoring-failures.md`",
                "the habeas skill's `references/distributed-requirements.md`",
                "\"Disagreeing assessments\" in the habeas-evidence skill",
            ][..],
        ),
        (
            "habeas-refactor",
            &[
                "following the habeas-evidence skill",
                "under the habeas-requirements skill",
                "needs reassessment with habeas-evidence",
            ][..],
        ),
    ] {
        assert_phrases(name, referrals);
        // No skill restates what another skill is the home of.
        let text = bundled_skill(name);
        for home in SKILLS.into_iter().filter(|home| *home != name) {
            for marker in home_markers(home) {
                assert!(!text.contains(marker), "{name} restates {marker:?}");
            }
        }
    }
}

// {test}`requirements.cli.skill_structure.habeas`
#[test]
fn the_habeas_skill_is_home_of_routing_inspection_syntax_and_shared_gotchas() {
    let raw = skill_md("habeas");
    assert_text(
        "routing",
        &section(raw, "## Workflow"),
        &["| Task | Skill |"],
    );
    assert_text(
        "inspecting",
        &section(raw, "## Inspecting"),
        &["`habeas status [<selection>]`", "`habeas info <selection>`"],
    );
    assert_text(
        "syntax",
        &section(raw, "## Requirements, examples, and definitions"),
        &[
            "fenced `{req}` directive",
            "An `{example}`",
            "A `{definition}`",
        ],
    );
    assert_text(
        "references",
        &section(raw, "## References"),
        &[
            "Write a reference with a full name in a comment on the relevant source line",
            "Fence a reference",
        ],
    );
    assert_text(
        "gotchas",
        &section(raw, "## Gotchas"),
        &["Reference discovery scans the working directory"],
    );
    assert_text(
        "distributed requirements",
        skill_file("habeas", "references/distributed-requirements.md"),
        &["# Distributed requirements"],
    );
    assert_text(
        "syntax details",
        skill_file("habeas", "references/syntax-details.md"),
        &["## Full names in nested chapters", "## Anchors"],
    );
    assert_home("habeas");
}

// {test}`requirements.cli.skill_structure.requirements`
#[test]
// {test}`requirements.cli.behavior_review_guidance`
fn the_requirements_skill_is_home_of_drafting_review_references_and_criteria() {
    let raw = skill_md("habeas-requirements");
    for (phrase, topic) in [
        ("Draft. Write drafts", "drafting"),
        ("Review. Sort the new and changed requirements", "reviewing"),
        ("**Gate:**", "agreeing"),
    ] {
        assert!(
            workflow_steps("habeas-requirements")
                .iter()
                .any(|(_, text)| text.contains(phrase)),
            "{topic}"
        );
    }
    assert_text(
        "choosing references",
        &section(raw, "## Choosing references"),
        &["A *root* is"],
    );
    assert_text(
        "what the review checks",
        &section(raw, "## What the review checks"),
        &[
            "obligations, relevant input classes, condition combinations, state transitions, boundaries, and failure cases no test runs and asserts",
            "The supervising agent must still check that the code fulfills each applicable requirement",
        ],
    );
    assert_text(
        "requirement review criteria",
        &section(
            skill_file("habeas-requirements", "references/review-prompt.md"),
            "## Criteria",
        ),
        &["**Compound:**", "**Checkable:**", "**One reading:**"],
    );
    assert_home("habeas-requirements");
}

// {test}`requirements.authoring.batch.skills`
// {test}`requirements.authoring.batch`
// {test}`requirements.cli.skill_structure.evidence`
#[test]
fn the_evidence_skill_is_home_of_authoring_findings_and_assessment_outcomes() {
    let raw = skill_md("habeas-evidence");
    assert_text(
        "authoring workflow",
        &section(raw, "## Workflow"),
        &["`habeas author --all`"],
    );
    assert_text(
        "fixing findings",
        &section(raw, "## Fixing findings"),
        &[
            "| Finding | Action |",
            "### Missing test and example references",
        ],
    );
    assert_text(
        "disagreeing assessments",
        &section(raw, "## Disagreeing assessments"),
        &["The goal is"],
    );
    assert_text(
        "commit message",
        &section(raw, "## Rules"),
        &["in the message of the commit that makes it"],
    );
    assert_text(
        "FIXME judgments",
        skill_file("habeas-evidence", "references/fixme.md"),
        &["# FIXME judgments"],
    );
    let reviews = skill_file("habeas-evidence", "references/reviews.md");
    assert_text(
        "reviews",
        reviews,
        &["## Citation reviews", "## Site reviews"],
    );
    assert_home("habeas-evidence");
}

// {test}`requirements.cli.skill_structure.bootstrap`
#[test]
fn the_bootstrap_skill_is_home_of_deriving_an_initial_requirement_set() {
    let raw = skill_md("habeas-bootstrap-requirements");
    for heading in [
        "## Inventories",
        "## Proposing requirements",
        "## Tagging",
        "## Report",
    ] {
        section(raw, heading);
    }
    let proposing = collapse(&section(raw, "## Proposing requirements"));
    assert!(proposing.contains("Write one requirement per obligation a user could rely on"));
    assert!(proposing.contains("Label each proposal and act on the label"));
    let tagging = collapse(&section(raw, "## Tagging"));
    assert!(tagging.contains("`{test}` on tests and `{impl}` on roots"));
    assert!(
        tagging
            .contains("Map each other inventoried item to the requirement whose root reaches it")
    );
    let report = section(raw, "## Report");
    for field in [
        "Tests mapped:",
        "Items mapped:",
        "Independent recount:",
        "Gaps:",
    ] {
        assert!(report.contains(field), "{report}");
    }
    assert_home("habeas-bootstrap-requirements");
}

// {test}`requirements.cli.skill_structure.refactor`
#[test]
fn the_refactor_skill_is_home_of_moves_and_requirement_renames() {
    assert_text(
        "habeas-refactor workflow",
        &section(skill_md("habeas-refactor"), "## Workflow"),
        &[
            "move the `{req}` directive to its new chapter",
            "a file or directory: `--map src/config.rs=src/settings.rs`",
            "a node: `--map",
            "a definition: `--map requirements.cli.check=requirements.core.check`",
        ],
    );
    assert_phrases(
        "habeas-refactor",
        &["Renaming a requirement's ID is a definition mapping"],
    );
    assert_home("habeas-refactor");
}

/// A bundled skill's front matter as key and raw value pairs, one per line.
/// Panics unless every line is a `key: value` pair whose value, if it is a
/// plain (unquoted) YAML scalar, contains no `": "`, which YAML rejects there.
// {cite}`habeas:util`
fn front_matter(name: &str) -> Vec<(&'static str, &'static str)> {
    let raw = skill_md(name);
    let body = raw
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .unwrap_or_else(|| panic!("{name} has no front matter"))
        .0;
    body.lines()
        .map(|line| {
            let (key, value) = line
                .split_once(": ")
                .unwrap_or_else(|| panic!("{name}: {line:?} is not `key: value`"));
            assert!(
                !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "{name}: key {key:?}"
            );
            let quoted = value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"'))
                    || (value.starts_with('\'') && value.ends_with('\'')));
            if !quoted {
                assert!(
                    !value.contains(": ") && !value.ends_with(':'),
                    "{name}: plain YAML scalar for {key} contains \": \": {value}"
                );
                assert!(
                    !value.contains(" #"),
                    "{name}: {key} contains a YAML comment"
                );
            }
            (key, value)
        })
        .collect()
}

// {test}`requirements.cli.skill_conventions`
#[test]
fn bundled_skill_descriptions_say_when_to_use_them() {
    // Each skill's front matter is valid YAML with the name and description
    // Symposium requires; a skill whose front matter fails to parse is skipped.
    for name in SKILLS {
        let fields = front_matter(name);
        let field = |key: &str| {
            let values = fields
                .iter()
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| *v)
                .collect::<Vec<_>>();
            assert_eq!(values.len(), 1, "{name}: {key}");
            values[0]
        };
        assert_eq!(field("name"), name);
        let description = field("description");
        assert!(!description.trim().is_empty(), "{name}");
        assert!(
            description.chars().count() <= 1024,
            "{name}: description has {} characters",
            description.chars().count()
        );
        assert_eq!(description, self::description(name));
    }
    for (name, when) in [
        (
            "habeas",
            "Use at the start of any work in a project that tracks requirements with Habeas",
        ),
        (
            "habeas-requirements",
            "Use during design sessions and before changing code, tests, or requirement text",
        ),
        (
            "habeas-evidence",
            "Use when Habeas evidence needs creating or refreshing",
        ),
        (
            "habeas-bootstrap-requirements",
            "Use when adopting Habeas in an existing codebase",
        ),
        (
            "habeas-refactor",
            "Use when a change moves code, tests, or requirements",
        ),
    ] {
        let description = description(name);
        assert!(description.starts_with(when), "{name}: {description}");
        // A skill a description names is a bundled one.
        for word in description.split(|c: char| !(c.is_alphanumeric() || c == '-')) {
            if word.starts_with("habeas-") {
                assert!(SKILLS.contains(&word), "{name} names {word}");
            }
        }
    }
    // Skills an agent could confuse name the other to use instead.
    for (name, instead) in [
        ("habeas-requirements", "use habeas-refactor"),
        ("habeas-requirements", "use habeas-evidence"),
        ("habeas-evidence", "use habeas-refactor first"),
        ("habeas-bootstrap-requirements", "use habeas-evidence"),
        ("habeas-refactor", "use habeas-requirements"),
    ] {
        assert!(description(name).contains(instead), "{name}: {instead}");
    }
}

// {test}`requirements.cli.skill_conventions.workflow`
#[test]
fn bundled_skills_open_with_their_workflow_as_ordered_steps() {
    for name in SKILLS {
        let raw = skill_md(name);
        let first = raw.lines().find(|line| line.starts_with("## ")).unwrap();
        assert_eq!(first, "## Workflow", "{name}");
        let numbers = workflow_steps(name)
            .into_iter()
            .map(|(number, _)| number)
            .collect::<Vec<_>>();
        assert!(numbers.len() >= 2, "{name}: {numbers:?}");
        assert_eq!(
            numbers,
            (1..=numbers.len() as u32).collect::<Vec<_>>(),
            "{name}"
        );
    }
}

// {test}`requirements.authoring.batch.skills`
// {test}`requirements.authoring.batch`
// {test}`requirements.cli.skill_conventions.next`
#[test]
fn bundled_skill_workflows_end_by_naming_the_skill_for_the_next_task() {
    for (name, next) in [
        // The habeas skill's next task is the one its routing table picks.
        ("habeas", &["Follow that skill"][..]),
        (
            "habeas-requirements",
            &["Next, follow the habeas-evidence skill"][..],
        ),
        (
            "habeas-evidence",
            &[
                "Next: for findings that need code or tests, or requirement text that must change, return to the habeas-requirements skill",
            ][..],
        ),
        (
            "habeas-bootstrap-requirements",
            &["Next: for gap-list items the user decides, follow the habeas-requirements skill"][..],
        ),
        (
            "habeas-refactor",
            &[
                "Next, reassess what remains stale with `habeas author --all`, following the habeas-evidence skill",
                "then make any behavior or text changes as separate commits under the habeas-requirements skill",
            ][..],
        ),
    ] {
        let (_, last) = workflow_steps(name).pop().unwrap();
        assert_text(&format!("{name}'s last step"), &last, next);
    }
    // The table the habeas skill routes from names every other skill.
    let table = step("habeas", 1);
    for name in SKILLS.into_iter().filter(|name| *name != "habeas") {
        assert!(table.contains(&format!("| {name} |")), "{name}");
    }
}

// {test}`requirements.cli.skill_conventions.references`
#[test]
fn bundled_skills_say_when_to_read_each_reference_file() {
    let links = [
        (
            "habeas",
            "references/ci.md",
            "Use the [CI example](references/ci.md) when adding these steps to an existing workflow; setup configures the collector and static validation test, while CI integration belongs in the project's workflow",
        ),
        (
            "habeas",
            "references/distributed-requirements.md",
            "For an obligation that applies separately at each of many sites, such as a convention every validation function follows, read [references/distributed-requirements.md](references/distributed-requirements.md) before drafting it, and whenever you edit a `{req}` that contains `{sites}` or `{violations}`",
        ),
        (
            "habeas",
            "references/syntax-details.md",
            "If a file that implements or tests a requirement cannot carry a comment, such as a shipped skill or a stylesheet copied into other projects, or a requirement lives in a nested chapter, read [references/syntax-details.md](references/syntax-details.md)",
        ),
        (
            "habeas-requirements",
            "references/review-prompt.md",
            "For each group, start a read-only subagent, all in parallel. Tell it to read this skill's `references/review-prompt.md`",
        ),
        (
            "habeas-evidence",
            "references/authoring-failures.md",
            "If authoring fails on configuration, credentials, throttling, or a denied mandatory input, read [references/authoring-failures.md](references/authoring-failures.md)",
        ),
        (
            "habeas-evidence",
            "references/fixme.md",
            "| a real gap the user agrees to defer, a FIXME judgment, or a `{fixme}` issue that closed | read [references/fixme.md](references/fixme.md) |",
        ),
        (
            "habeas-evidence",
            "references/reviews.md",
            "| false citation or site review | read [references/reviews.md](references/reviews.md) |",
        ),
        (
            "habeas-evidence",
            "../habeas/references/ci.md",
            "For CI integration, recommend the separate collection and check steps in the Habeas [CI example](../habeas/references/ci.md); collection alone does not enforce the policy.",
        ),
        (
            "habeas-bootstrap-requirements",
            "../habeas/references/ci.md",
            "Recommend separate successful collection and `habeas coverage-check` steps in project CI, using the Habeas [CI example](../habeas/references/ci.md). Collection alone does not enforce the coverage policy.",
        ),
        (
            "habeas",
            "references/fixme.md",
            "`{fixme}` acknowledges a deferred gap (the habeas-evidence skill's `references/fixme.md`).",
        ),
        (
            "habeas-requirements",
            "references/fixme.md",
            "To defer a requirement gap the user agrees to, use `{fixme}` as the habeas-evidence skill's `references/fixme.md` describes.",
        ),
        (
            "habeas-bootstrap-requirements",
            "references/authoring-failures.md",
            "If it fails, read the habeas-evidence skill's `references/authoring-failures.md`.",
        ),
        (
            "habeas-bootstrap-requirements",
            "references/fixme.md",
            "the resulting false judgment stays on the gap list, or gets a `{fixme}` reference if the user defers it (the habeas-evidence skill's `references/fixme.md`).",
        ),
        (
            "habeas-bootstrap-requirements",
            "references/distributed-requirements.md",
            "When a convention applies on its own at many sites, such as how every validation function continues after a failed check, propose a distributed requirement instead of marking each site `{impl}`; read the habeas skill's `references/distributed-requirements.md`.",
        ),
        (
            "habeas-evidence",
            "references/authoring-failures.md",
            "If authoring fails on configuration, credentials, throttling, or a denied mandatory input, read [references/authoring-failures.md](references/authoring-failures.md).",
        ),
    ];
    for (name, _, link) in &links {
        assert!(
            collapse(skill_md(name)).contains(link),
            "{name} lacks {link:?}"
        );
    }
    let reference_guidance = [
        (
            "habeas-requirements",
            "references/review-prompt.md",
            "**Distributed:** for a requirement with `{sites}` or `{violations}` queries, apply the Do and Don't lists in the habeas skill's `references/distributed-requirements.md`.",
        ),
        (
            "habeas-evidence",
            "references/reviews.md",
            "A distributed requirement (the habeas skill's `references/distributed-requirements.md`) gets a site review for each site, authored by `habeas author --all` or, for one requirement, `habeas author sites:<full-name>`.",
        ),
        (
            "habeas",
            "references/distributed-requirements.md",
            "Don't re-run a false site review for a different result; fix the site, or tighten the queries or the text, as the habeas-evidence skill's `references/reviews.md` describes.",
        ),
    ];
    for (name, file, guidance) in &reference_guidance {
        let (_, text) = skill_files(name)
            .iter()
            .find(|(path, _)| path == file)
            .unwrap();
        assert!(
            collapse(text).contains(guidance),
            "{name}/{file} lacks {guidance:?}"
        );
    }
    let pointers = regex::Regex::new(
        r"\]\((?:[^)]*/)?references/[^)]*\.md(?:#[^)]*)?\)|`[^`\n]*references/[^`\n]*\.md`",
    )
    .unwrap();
    for name in SKILLS {
        let text = collapse(skill_md(name));
        for (file, source) in skill_files(name) {
            let source = collapse(source);
            for pointer in pointers.find_iter(&source) {
                let guidance = if *file == "SKILL.md" {
                    links
                        .iter()
                        .filter(|(skill, _, _)| *skill == name)
                        .map(|(_, _, sentence)| *sentence)
                        .collect::<Vec<_>>()
                } else {
                    reference_guidance
                        .iter()
                        .filter(|(skill, path, _)| *skill == name && path == file)
                        .map(|(_, _, sentence)| *sentence)
                        .collect::<Vec<_>>()
                };
                assert!(
                    guidance.iter().any(|sentence| {
                        source.match_indices(sentence).any(|(start, sentence)| {
                            start <= pointer.start() && pointer.end() <= start + sentence.len()
                        })
                    }),
                    "{name}/{file}: reference without checked reading guidance: {}",
                    pointer.as_str()
                );
            }
        }
        for (path, _) in &skill_files(name)[1..] {
            let found = links
                .iter()
                .filter(|(skill, file, _)| *skill == name && file == path)
                .collect::<Vec<_>>();
            assert!(!found.is_empty(), "{name} links {path} with no check here");
            for (_, _, link) in found {
                assert!(text.contains(link), "{name} lacks {link:?}");
            }
        }
    }
}

// {test}`requirements.cli.overview_skill`
#[test]
fn the_habeas_skill_is_used_at_the_start_of_any_work_in_a_habeas_project() {
    let description = description("habeas");
    assert!(description.starts_with(
        "Use at the start of any work in a project that tracks requirements with Habeas"
    ));
    for sign in [
        "a `habeas` dev-dependency",
        "a `habeas.toml`",
        "`{req}` directives in its mdBook",
        "`{impl}`/`{test}`/`{cite}` references in code",
    ] {
        assert!(description.contains(sign), "{sign}");
    }
}

// {test}`requirements.authoring.batch.skills`
// {test}`requirements.authoring.batch`
// {test}`requirements.cli.overview_skill.routing`
#[test]
fn the_habeas_skill_routes_each_task_to_the_skill_that_covers_it() {
    let rows = skill_md("habeas")
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('|'))
        .collect::<Vec<_>>();
    for (task, skill) in [
        (
            &[
                "A design session",
                "any change to behavior, code, tests, or requirement text",
                "including renaming code in place",
            ][..],
            "habeas-requirements",
        ),
        (
            &[
                "Moving code, tests, or requirements to another file, chapter, or outline node",
                "renaming a requirement",
            ][..],
            "habeas-refactor",
        ),
        (
            &[
                "Creating or refreshing evidence",
                "`habeas coverage` or `habeas status` reports Habeas findings",
            ][..],
            "habeas-evidence",
        ),
        (
            &["Adopting Habeas in an existing codebase"][..],
            "habeas-bootstrap-requirements",
        ),
    ] {
        let row = rows
            .iter()
            .find(|row| task.iter().all(|part| row.contains(part)))
            .unwrap_or_else(|| panic!("no row for {task:?}"));
        let cells = row
            .split('|')
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(cells.last(), Some(&skill), "{row}");
    }
    assert!(step("habeas", 1).starts_with("Pick the skill for the task"));
}

// {test}`requirements.cli.overview_skill.move_then_edit`
#[test]
fn the_habeas_skill_does_a_move_that_also_edits_as_the_move_first() {
    assert_text(
        "habeas workflow",
        &step("habeas", 2),
        &[
            "A change that both moves and edits code, tests, or requirements is the move first (habeas-refactor), then the edit under the skill the table gives for it",
        ],
    );
}

// {test}`requirements.cli.overview_skill.setup`
#[test]
fn the_habeas_skill_asks_before_setup_and_does_no_work_without_it() {
    assert_text(
        "habeas workflow",
        &step("habeas", 1),
        &[
            "If Habeas is not configured yet (no `tests/habeas.rs` calling `habeas::validate()`), ask the user before running `habeas setup`",
            "if setup is not completed, do no Habeas requirements work in the project",
        ],
    );
}

// {test}`requirements.cli.overview_skill.new_project`
#[test]
fn the_habeas_skill_starts_a_new_project_with_the_requirements_skill() {
    let routing = step("habeas", 1);
    assert_text(
        "habeas workflow",
        &routing,
        &[
            "Adopting Habeas in an existing codebase, or most of the code has no references | habeas-bootstrap-requirements",
            "A new project with little code starts with habeas-requirements, not habeas-bootstrap-requirements, even though most of its code has no references",
        ],
    );
}

// {test}`requirements.cli.requirements_skill`
#[test]
fn the_requirements_skill_is_used_for_design_and_before_any_change() {
    let description = description("habeas-requirements");
    for phrase in [
        "Use during design sessions and before changing code, tests, or requirement text in a project that tracks requirements with Habeas",
        "even when the user only asks for a feature, bug fix,",
        "and never says \"requirement\"",
    ] {
        assert!(description.contains(phrase), "{phrase}");
    }
}

// {test}`requirements.cli.requirements_review_skill`
#[test]
// {test}`requirements.cli.behavior_review_guidance`
fn the_requirements_skill_commits_agreed_requirements_before_code() {
    const SKILL: &str = "habeas-requirements";
    assert_phrases(
        SKILL,
        &[
            "Every end-user-observable result of the code, including errors and input handling, must follow from a requirement the user agreed to",
        ],
    );
    let draft = step_of(SKILL, "Write drafts");
    let review = step_of(SKILL, "start a read-only subagent");
    let gate = step_of(
        SKILL,
        "**Gate:** no implementation or test code, and no commit, until the user has agreed to, rejected, or deferred every group",
    );
    let commit = step_of(
        SKILL,
        "then commit it, all groups together, before any code",
    );
    let implement = step_of(SKILL, "Implement and test");
    assert!(draft < review && review < gate && gate < commit && commit < implement);
}

// {test}`requirements.cli.requirements_review_skill.agreed_text`
#[test]
// {test}`requirements.cli.requirements_review_skill`
fn the_requirements_skill_reviews_every_change_to_agreed_text() {
    let workflow = collapse(skill_md("habeas-requirements"));
    assert!(workflow.contains("If the change adds, alters, or removes no observable behavior"));
    assert!(workflow.contains("an existing requirement already specifies it (most bug fixes), tell the user which requirement covers it"));
    assert!(
        description("habeas-requirements")
            .contains("before changing code, tests, or requirement text")
    );
    assert_eq!(
        step_of(
            "habeas-requirements",
            "Sort the new and changed requirements into groups"
        ),
        3
    );
    assert_phrases(
        "habeas-requirements",
        &[
            "Every change to agreed text, including a rewording for precision or removing a requirement, goes through steps 3 to 5 before it is committed",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.no_change`
#[test]
fn the_requirements_skill_skips_drafting_when_no_requirement_changes() {
    const SKILL: &str = "habeas-requirements";
    assert_text(
        "step 1",
        &step(SKILL, 1),
        &[
            "If the change adds, alters, or removes no observable behavior",
            "or an existing requirement already specifies it (most bug fixes), tell the user which requirement covers it, or that none is needed, and go to step 6",
        ],
    );
    assert_eq!(step_of(SKILL, "Implement and test"), 6);
}

// {test}`requirements.cli.requirements_review_skill.drafts`
#[test]
fn the_requirements_skill_writes_drafts_as_unstaged_edits_without_markers() {
    assert_text(
        "draft step",
        &step(
            "habeas-requirements",
            step_of("habeas-requirements", "Write drafts"),
        ),
        &[
            "Write drafts from the request straight into the chapter as uncommitted, unstaged edits, with no draft marker",
            "For a new chapter, add it to `SUMMARY.md` and `git add -N` it",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.drafts.rough`
#[test]
fn the_requirements_skill_allows_rough_drafts_before_review() {
    assert_text(
        "draft step",
        &step(
            "habeas-requirements",
            step_of("habeas-requirements", "Write drafts"),
        ),
        &[
            "Drafts may be high-level, compound, or incomplete",
            "Ask the user only what the request can't answer; the review in step 3 finds the rest",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.drafts.foreign_edits`
#[test]
fn the_requirements_skill_asks_about_foreign_edits_before_drafting() {
    const SKILL: &str = "habeas-requirements";
    let ask = step_of(
        SKILL,
        "If it has uncommitted edits you did not make in this task, ask the user whether they belong to it",
    );
    assert!(step(SKILL, ask).contains("Run `git status` on the book's source directory"));
    assert!(ask < step_of(SKILL, "Write drafts"));
}

// {test}`requirements.cli.requirements_review_skill.review`
#[test]
fn the_requirements_skill_reviews_each_group_with_a_parallel_read_only_subagent() {
    const SKILL: &str = "habeas-requirements";
    let review = step_of(SKILL, "start a read-only subagent");
    assert_text(
        "review step",
        &step(SKILL, review),
        &[
            "Sort the new and changed requirements into groups",
            "requirements that cite each other or describe one feature",
            "For each group, start a read-only subagent, all in parallel",
        ],
    );
    assert!(review < step_of(SKILL, "Present each group to the user"));
}

// {test}`requirements.cli.requirements_review_skill.review.inputs`
#[test]
fn the_requirements_skill_gives_reviewers_the_prompt_names_and_brief() {
    assert_text(
        "review step",
        &step(
            "habeas-requirements",
            step_of("habeas-requirements", "start a read-only subagent"),
        ),
        &[
            "Tell it to read this skill's `references/review-prompt.md` and the habeas skill's `SKILL.md` by absolute path",
            "give it the group's full names and a brief: what the user asked for, the decisions already made, and the open choices already noted",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review.fallback`
#[test]
fn the_requirements_skill_reviews_groups_itself_without_subagents() {
    const SKILL: &str = "habeas-requirements";
    let fallback = step_of(
        SKILL,
        "If you can't start subagents, review each group yourself against the prompt, one group at a time",
    );
    assert!(fallback < step_of(SKILL, "Present each group to the user"));
}

// {test}`requirements.cli.requirements_review_skill.present`
#[test]
fn the_requirements_skill_presents_exact_text_and_design_questions() {
    assert_phrases(
        "habeas-requirements",
        &[
            "Present each group to the user: its exact text, including any `{sites}` and `{violations}` queries, and the design questions the review returned, each with its options and your recommendation",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.present.apply`
#[test]
fn the_requirements_skill_applies_and_reconciles_reviews_before_presenting() {
    const SKILL: &str = "habeas-requirements";
    let apply = step_of(SKILL, "Apply the revised text the reviews return");
    assert_text(
        "review step",
        &step(SKILL, apply),
        &[
            "reconcile reviews that clash, such as two that split the same requirement differently",
            "a clash whose resolution changes what is promised becomes a design question",
        ],
    );
    assert!(apply < step_of(SKILL, "Present each group to the user"));
}

// {test}`requirements.cli.requirements_review_skill.present.mechanical`
#[test]
fn the_requirements_skill_shows_mechanical_changes_without_asking() {
    assert_phrases(
        "habeas-requirements",
        &[
            "Show text that was already agreed or that the user supplied as a diff against that text, then a \"Mechanical:\" list of the changes",
            "Don't raise mechanical changes to new text as questions",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.present.outside`
#[test]
fn the_requirements_skill_shows_edits_outside_a_group_and_added_examples() {
    assert_in_order(
        "habeas-requirements",
        &[
            "as a diff against that text, then a \"Mechanical:\" list",
            "Show the edits reviewers made outside their group the same way, and list added `{example}`s, which each need a test",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.present.rereview`
#[test]
fn the_requirements_skill_rereviews_a_group_a_decision_extends() {
    assert_text_in_order(
        "present step",
        &step(
            "habeas-requirements",
            step_of("habeas-requirements", "Present each group to the user"),
        ),
        &[
            "Apply the user's decisions",
            "If a decision adds an obligation no reviewer saw, review that group again",
            "**Gate:**",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.agreement`
#[test]
fn the_requirements_skill_gates_commit_and_code_on_every_group_being_decided() {
    assert_phrases(
        "habeas-requirements",
        &[
            "**Gate:** no implementation or test code, and no commit, until the user has agreed to, rejected, or deferred every group",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.agreement.what_counts`
#[test]
fn the_requirements_skill_says_what_counts_as_agreement() {
    assert_phrases(
        "habeas-requirements",
        &[
            "Exact text the user supplied, or explicit agreement earlier in the conversation, counts; a general request to build the feature does not",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.agreement.no_user`
#[test]
fn the_requirements_skill_stops_and_reports_when_it_cannot_ask_the_user() {
    assert_phrases(
        "habeas-requirements",
        &[
            "If you cannot ask the user in this session, stop, leave the drafts uncommitted, and report them with the design questions",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.commit`
#[test]
// {test}`requirements.cli.requirements_review_skill.text_change.uncovered`
fn the_requirements_skill_commits_every_group_together_before_code() {
    const SKILL: &str = "habeas-requirements";
    let commit = step_of(
        SKILL,
        "then commit it, all groups together, before any code",
    );
    assert!(step(SKILL, commit).contains("leave out unrelated edits found in step 1"));
    assert!(commit > step_of(SKILL, "**Gate:**"));
}

// {test}`requirements.cli.requirements_review_skill.commit.revert`
#[test]
fn the_requirements_skill_reverts_rejected_and_deferred_drafts_before_committing() {
    assert_text_in_order(
        "commit step",
        &step(
            "habeas-requirements",
            step_of("habeas-requirements", "all groups together"),
        ),
        &[
            "Revert drafts the user rejected or deferred (`git restore -p`) and list them in your report",
            "then commit it",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.commit.check`
#[test]
fn the_requirements_skill_checks_the_book_holds_exactly_the_agreed_text() {
    assert_phrases(
        "habeas-requirements",
        &["Check with `git diff` that the book holds exactly the agreed text, then commit it"],
    );
}

// {test}`requirements.cli.requirements_review_skill.commit.validation`
#[test]
fn the_requirements_skill_expects_the_requirements_commit_to_fail_validation() {
    assert_phrases(
        "habeas-requirements",
        &[
            "This commit fails validation until evidence is authored; that is expected, as only the pull request as a whole must pass",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.commit.design_session`
#[test]
fn the_requirements_skill_stops_after_the_commit_in_a_design_session() {
    assert_text_in_order(
        "commit step",
        &step(
            "habeas-requirements",
            step_of("habeas-requirements", "all groups together"),
        ),
        &[
            "then commit it",
            "In a design session with no code to write, stop here",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.text_change`
#[test]
fn the_requirements_skill_stops_dependent_work_when_agreed_text_must_change() {
    assert_phrases(
        "habeas-requirements",
        &[
            "If implementation shows that agreed text must change, stop work that depends on it and take the changed requirements through steps 3 to 5 first",
        ],
    );
    for (number, start) in [(3, "Review."), (4, "Present"), (5, "Commit.")] {
        assert!(step("habeas-requirements", number).starts_with(start));
    }
}

// {test}`requirements.cli.requirements_review_skill.text_change.uncovered`
#[test]
fn the_requirements_skill_drafts_a_requirement_for_uncovered_behavior() {
    assert!(step("habeas-requirements", 3).starts_with("Review."));
    assert!(step("habeas-requirements", 4).starts_with("Present each group to the user"));
    assert_phrases(
        "habeas-requirements",
        &["Behavior no requirement covers goes back to step 2"],
    );
    assert!(step("habeas-requirements", 2).starts_with("Draft."));
}

// {test}`requirements.cli.requirements_review_skill.text_change.rename`
#[test]
fn the_requirements_skill_renames_requirements_through_refactor_before_editing() {
    assert_phrases(
        "habeas-requirements",
        &[
            "Renaming or moving a committed requirement is a habeas-refactor task, agreed with the user and committed before its text changes",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.code_rename`
#[test]
fn the_requirements_skill_needs_no_review_for_renaming_code_in_place() {
    assert_phrases(
        "habeas-requirements",
        &[
            "Restructuring code in place, including renaming an item, needs no requirement review, but references move with the code and the evidence is reassessed",
        ],
    );
}

/// The review prompt the habeas-requirements skill supplies, raw.
// {cite}`habeas:util`
fn review_prompt() -> &'static str {
    skill_file("habeas-requirements", "references/review-prompt.md")
}

/// The review prompt's text from `start` up to `end`, collapsed.
// {cite}`habeas:util`
fn review_prompt_between(start: &str, end: &str) -> String {
    let text = collapse(review_prompt());
    let (_, rest) = text.split_once(start).unwrap_or_else(|| panic!("{start}"));
    let (span, _) = rest.split_once(end).unwrap_or_else(|| panic!("{end}"));
    span.to_owned()
}

// {test}`requirements.cli.requirements_review_skill.review_prompt`
#[test]
fn the_review_prompt_makes_mechanical_changes_and_returns_design_questions() {
    assert_text(
        "review prompt",
        &collapse(review_prompt()),
        &[
            "Don't edit files; make your changes in the revised text you return",
            "**Mechanical changes:** make them yourself in the revised text, and never phrase them as questions",
            "**Design questions:** return these; the user decides",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.context`
#[test]
fn the_review_prompt_reads_the_syntax_drafts_chapter_and_related_requirements() {
    assert_text(
        "review prompt",
        &collapse(review_prompt()),
        &[
            "Read the habeas skill's `SKILL.md` first for the directive syntax",
            "The drafts are uncommitted edits in the book: `git diff` on the book's source directory shows them",
            "Read the surrounding chapter and every requirement the group cites or overlaps",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.brief`
#[test]
fn the_review_prompt_does_not_reraise_the_brief() {
    assert_text_in_order(
        "review prompt",
        &collapse(review_prompt()),
        &[
            "the decisions already made, and the open choices already noted",
            "Don't re-raise those",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.mechanical`
#[test]
fn the_review_prompt_lists_the_mechanical_changes() {
    assert_text(
        "mechanical changes",
        &review_prompt_between("**Mechanical changes:**", "**Design questions:**"),
        &[
            "Split a compound requirement",
            "Clarify an obligation whose intent is clear while preserving whether behavior is required, recommended, or permitted",
            "Do not automatically convert ordinary prose or commented API declarations to RFC keywords, or strengthen or weaken what the draft promises",
            "Fix wording whose resolution is obvious: vague terms, inconsistent terms, an ambiguity with one sensible reading",
            "Add an `{example}` where a concrete case pins an obligation down",
            "Update other requirements a change makes stale",
        ],
    );
    assert_text(
        "mechanical changes",
        &review_prompt_between("**Mechanical changes:**", "**Design questions:**"),
        &["make them yourself in the revised text, and never phrase them as questions"],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.names`
#[test]
fn the_review_prompt_never_renames_and_names_split_parts() {
    assert_text(
        "mechanical changes",
        &review_prompt_between("**Mechanical changes:**", "**Design questions:**"),
        &[
            "Never rename or move a committed requirement; if its name is wrong, raise it as a design question",
            "When you split one, keep its full name on the core obligation and name the parts `<name>.<part>`",
            "List every new name",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.design`
#[test]
fn the_review_prompt_lists_the_design_questions_with_options_and_recommendation() {
    assert_text(
        "design questions",
        &review_prompt_between("**Design questions:**", "## Finding gaps"),
        &[
            "A gap: a case the text says nothing about, where either answer is plausible",
            "A conflict with another requirement; cite it by full name",
            "Whether behavior is required, recommended, or permitted, when the choice depends on the user's intent",
            "An obligation nothing could check, where any fix changes what is promised",
            "For each question give why it matters, the options, and your recommendation",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.compound`
#[test]
fn the_review_prompt_splits_compound_requirements() {
    assert_text(
        "criteria",
        &section(review_prompt(), "## Criteria"),
        &[
            "**Compound:** a requirement that lists several independent forms, checks, or outputs",
            "An additional promise introduced with \"also\" is a hint, regardless of whether the text uses RFC keywords",
            "could one part be implemented, change, or fail while another holds? Then split it",
            "Move shared detail, such as a template or a format, into its own requirement that the others cite",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.criteria`
#[test]
fn the_review_prompt_criteria_find_ambiguous_uncheckable_and_prescriptive_text() {
    assert_text(
        "criteria",
        &section(review_prompt(), "## Criteria"),
        &[
            "**Checkable:** a reviewer can judge the obligation from the requirement text, the code, and the tests, and something would fail if it were broken",
            "**One reading:** text a careful reviewer could read two ways is a finding",
            "**Outcome, not implementation:** the text says what holds",
            "Public API declarations specify an observable interface",
            "their accompanying comments can specify semantic guarantees",
            "Distinguish these from prescribing internal implementation details that the contract does not need",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.distributed`
#[test]
fn the_review_prompt_applies_the_distributed_guidance() {
    assert_text(
        "criteria",
        &section(review_prompt(), "## Criteria"),
        &[
            "for a requirement with `{sites}` or `{violations}` queries, apply the Do and Don't lists in the habeas skill's `references/distributed-requirements.md`",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.gaps`
#[test]
fn the_review_prompt_finds_gaps_case_by_case() {
    assert_text(
        "finding gaps",
        &section(review_prompt(), "## Finding gaps"),
        &[
            "For each requirement, list the inputs and states it applies to, its boundaries and failure cases (empty, missing, duplicate, invalid), and its observable outputs",
            "Then list the observable behavior the brief implies that no requirement in the group or the book states",
            "Each case the text does not decide is a gap: resolve it mechanically if only one answer is sensible, otherwise ask",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.examples`
#[test]
fn the_review_prompt_works_a_mechanical_example_and_a_design_question() {
    assert_text_in_order(
        "examples",
        &section(review_prompt(), "## Examples"),
        &[
            "Compound, with a mechanical fix:",
            "> The `refactor` command accepts",
            "Split into",
            "Not a question",
            "A design question:",
            "Options:",
            "Recommend",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.report`
#[test]
fn the_review_prompt_gives_a_report_template() {
    assert_text_in_order(
        "report",
        &section(review_prompt(), "## Report"),
        &[
            "### Revised text",
            "every requirement in the group",
            "as complete directives ready to paste, including new split requirements",
            "### Edits outside the group",
            "revised text of other requirements your changes make stale",
            "### Mechanical changes",
            "list new full names and added examples",
            "### Design questions",
        ],
    );
}

// {test}`requirements.cli.requirements_review_skill.review_prompt.no_questions`
#[test]
fn the_review_prompt_rejects_a_report_with_only_wording_changes() {
    assert_text_in_order(
        "report",
        &section(review_prompt(), "## Report"),
        &[
            "A report with only wording changes means you have not looked hard enough for gaps and for conflicts",
            "Look again",
            "If you still find no design questions, write \"No design questions.\"",
        ],
    );
}

// {test}`requirements.cli.bootstrap_skill`
#[test]
fn bootstrap_skill_is_bundled_and_directs_complete_inventories() {
    assert!(SKILLS.contains(&"habeas-bootstrap-requirements"));
    assert!(
        description("habeas-bootstrap-requirements")
            .starts_with("Use when adopting Habeas in an existing codebase"),
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &[
            // Read the code and tests.
            "Read the existing requirements, documentation, public entry points, implementation, and tests",
            "Follow behavior through the code",
            // Map every first-party test.
            "every first-party runnable test or test case",
            "Record the behavior each test checks; fill in requirement names once they are installed",
            "Every test must end up with a `{test}` reference to a requirement or example",
            // Map every end-user-visible source unit.
            "every function, method, struct, enum, and union, listed from the source to discover behavior no requirement states",
            "public APIs, commands, handlers, UI actions, configuration, outputs, errors, and distinct observable branches",
            "A tagged entry point doesn't mean every observable branch beneath it has a requirement",
            "Give every inventoried test and each requirement's roots their references",
        ],
    );
    // Report gaps; no claim of completeness before an independent recount.
    assert_in_order(
        "habeas-bootstrap-requirements",
        &[
            "recount both inventories from the source and tests without your lists",
            "- <item or behavior> (<file>:<line>): <reason>; <open question>",
            "Claim 100% only when both inventories have no unmapped items",
            "Don't silently exclude difficult cases",
        ],
    );
}

// {test}`requirements.cli.bootstrap_skill.review`
#[test]
fn bootstrap_skill_reviews_inferred_requirements_before_committing_or_tagging() {
    const SKILL: &str = "habeas-bootstrap-requirements";
    assert_phrases(SKILL, &["every requirement starts as a proposal"]);
    let propose = step_of(SKILL, "Propose requirements for the area");
    let review = step_of(
        SKILL,
        "Review, agree, and commit them through habeas-requirements steps 3 to 5",
    );
    let tag = step_of(SKILL, "Tag the area's tests and root items");
    assert!(propose < review && review < tag);
    assert!(step(SKILL, propose).contains("proposing any changes to their text"));
    assert_text(
        "review step",
        &step(SKILL, review),
        &[
            "a general request to bootstrap is not agreement to specific text",
            "don't commit a requirement or tag code against it until the user agrees to its text",
            "Remove drafts the user rejects, defers, or has not decided from the chapter, and keep them on the gap list",
        ],
    );
    // Each area's requirements are committed together, as habeas-requirements
    // commits all groups, before that area is tagged.
    assert!(
        section(skill_md(SKILL), "## Workflow")
            .contains(&format!("Repeat steps {propose} to 7 for each area"))
    );
    assert_phrases("habeas-requirements", &["commit it, all groups together"]);
}

// {test}`requirements.cli.pending_evidence_guidance`
#[test]
fn the_evidence_skill_reports_findings_expected_while_implementation_is_pending() {
    assert_text(
        "report step",
        &step(
            "habeas-evidence",
            step_of(
                "habeas-evidence",
                "Stop and report each finding that needs the user",
            ),
        ),
        &[
            "a missing record or false judgment whose rationale names only implementation that is still pending, which is expected",
            "Don't keep iterating on those",
        ],
    );
}

// {test}`requirements.authoring.batch.skills`
// {test}`requirements.cli.pending_evidence_guidance.no_placeholder`
#[test]
fn the_evidence_skill_never_writes_placeholder_evidence_for_pending_work() {
    assert_text_in_order(
        "report step",
        &step(
            "habeas-evidence",
            step_of(
                "habeas-evidence",
                "Stop and report each finding that needs the user",
            ),
        ),
        &[
            "names only implementation that is still pending",
            "never write placeholder evidence",
        ],
    );
}

// {test}`requirements.authoring.batch.skills`
// {test}`requirements.authoring.batch`
#[test]
fn bundled_skills_direct_the_agent_to_the_authoring_harness() {
    // habeas-evidence is the home of the authoring workflow.
    assert_phrases(
        "habeas-evidence",
        &[
            "`habeas author --all` assesses every definition whose evidence is missing, stale, or invalid and skips current ones",
            "Never write or edit evidence JSON, determinations, rationales, or inputs yourself, and never hand that to another agent",
            "Fix the source, tests, references, or requirement text instead",
        ],
    );
    // The other skills run the command or defer to habeas-evidence.
    assert_phrases(
        "habeas-requirements",
        &["Next, follow the habeas-evidence skill to author evidence and fix what it reports"],
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &[
            "Citation reviews are authored only by `habeas author --all`",
            "Follow the habeas-evidence workflow for this area's definitions",
            "Never write evidence yourself or ask another agent to",
        ],
    );
    assert_phrases(
        "habeas",
        &["Never write or edit evidence yourself, or ask another agent to"],
    );
}

// {test}`requirements.cli.info`
#[test]
fn bundled_skills_inspect_definitions_with_habeas_info() {
    assert_phrases(
        "habeas",
        &["Use `habeas info <selection>` to inspect requirements and examples."],
    );
    assert_phrases(
        "habeas",
        &[
            "`habeas info <selection>` prints requirement and example text, evidence state, rationale, inputs, and validation findings",
        ],
    );
    assert_phrases(
        "habeas-requirements",
        &["`habeas info <selection>` prints a requirement's text and state"],
    );
    assert_phrases(
        "habeas-evidence",
        &["`habeas info <name>` shows one definition's judgment, rationale, and findings"],
    );
}

// {test}`requirements.references.anchors.guidance`
#[test]
fn bundled_skills_limit_anchors_to_files_whose_items_cannot_carry_references() {
    assert_text(
        "syntax details",
        &section(
            skill_file("habeas", "references/syntax-details.md"),
            "## Anchors",
        ),
        &[
            "When a file that implements or tests a requirement cannot carry a reference",
            "Don't anchor a file whose items can carry a reference themselves",
        ],
    );
}

// {test}`requirements.cli.internal_detail_guidance`
// {test}`requirements.cli.behavior_review_guidance`
// {test}`requirements.references.procedure`
// {test}`requirements.references.structural_markers`
#[test]
fn bundled_skills_direct_the_reference_procedure_and_allow_unmarked_helpers() {
    // habeas-requirements is the home of the reference procedure; its steps
    // come in order.
    assert_text_in_order(
        "choosing references",
        &section(skill_md("habeas-requirements"), "## Choosing references"),
        &[
            "a type does when the requirement constrains its fields, variants, serialized form, or validation",
            "For each requirement or example an item could reference",
            "1. A test designed to verify it gets `{test}` in a comment belonging to that test source item",
            "Mark roots for stated structural obligations with `{impl}`",
            "when writing the code or when a structural reviewer recommends it",
            "3. Otherwise, code that should be re-checked when the requirement changes gets `{cite}`",
            "4. Otherwise, leave it unmarked",
            "An optional `` // {cite}`habeas:util` `` can explain that an item serves other code; it is not required bookkeeping",
            "propose a requirement stating the invariant and `{impl}` it",
            "Don't propose grouping requirements that state no checkable obligation",
            "An item that neither carries out a requirement nor serves other code needs a requirement or is not needed: report it to the user with a proposed requirement, or as dead code if nothing reaches it. Don't delete it unasked",
        ],
    );
    // The other skills refer to the procedure rather than restate it.
    assert_phrases(
        "habeas-evidence",
        &[
            "Ordinary functions, types, trait methods, and test helpers need no individual book connection",
            "Keep meaningful `{impl}` roots and optional explanatory citations",
        ],
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &[
            "\"Choosing references\" in the habeas-requirements skill",
            "during the inventory or when a structural reviewer recommends it",
            "write a requirement for the invariant they check",
            "An item that neither carries out a requirement nor serves other code goes on the gap list: it needs a requirement or is not needed",
        ],
    );
    for name in SKILLS
        .into_iter()
        .filter(|name| *name != "habeas-requirements")
    {
        assert!(
            !bundled_skill(name).contains("fields, variants, serialized form, or validation"),
            "{name} restates the reference procedure"
        );
    }
    for name in SKILLS {
        let text = bundled_skill(name);
        for grouping in [
            "internal.config_parsing",
            "catch-all",
            "internal-detail requirement",
        ] {
            assert!(!text.contains(grouping), "{name} suggests {grouping:?}");
        }
        let reference_guidance = text.replace("no explanation can waive them", "");
        for waiver in ["may waive", "can waive", "waiver applies", "is exempt"] {
            assert!(
                !reference_guidance.to_lowercase().contains(waiver),
                "{name} offers a waiver"
            );
        }
    }
}

// {test}`requirements.cli.behavior_review_guidance`
// {test}`requirements.references.procedure`
#[test]
fn bundled_skills_direct_behavior_review_against_requirements() {
    assert_phrases(
        "habeas-requirements",
        &[
            "A mock's prewritten verdict is an input to the test, not evidence that a real model reaches the right answer",
            "Test those operations with controlled responses",
        ],
    );
    assert!(
        skill_file("habeas-evidence", "references/fixme.md")
            .contains("A `{fixme}` counts only while each issue it names is open.")
    );
    // The three outcomes.
    assert_phrases(
        "habeas-evidence",
        &[
            "A judgment is one of three outcomes",
            "`true`: every applicable structural and behavioral obligation is supported",
            "`false`: supporting information is missing, sources do not support the subject, or there is a gap that no `{fixme}` reference acknowledges",
            "FIXME: `{fixme}` references acknowledge every remaining gap",
        ],
    );
    // Every observable branch, and no unspecified behavior.
    assert_phrases(
        "habeas-requirements",
        &[
            "Every end-user-observable result of the code, including errors and input handling, must follow from a requirement the user agreed to",
        ],
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &[
            "distinct observable branches",
            "every observable branch has been reviewed",
        ],
    );
    assert_phrases(
        "habeas-evidence",
        &["Behavior with no requirement needs one agreed with the user"],
    );
    // The requirement and example review criteria, including test adequacy and
    // justified absence of tests; habeas-requirements is their home.
    assert_text(
        "what the review checks",
        &section(skill_md("habeas-requirements"), "## What the review checks"),
        &[
            "The review checks stated structure and behavior independently",
            "implementation roots support signatures, relationships, ownership, and required",
            "delegation; tests support behavioral obligations",
            "Missing implementation or",
            "test edges must not hide an obligation needing that evidence",
            "Examples and distributed requirements retain",
            "their existing review tasks",
            "assertions whose expected results contradict the requirement",
            "too weak to rule out plausible requirement-violating behavior",
            "an applicable recommendation with inadequate tests",
            "text with two equally supported readings that lead to different testing judgments",
            "adequacy gap, explain what requirement-violating behavior those tests would accept",
            "check whether another reviewed test rules it out",
            "map each obligation assessed here to concrete test inputs and assertions",
            "Identify delegated obligations and established testing exemptions separately",
            "a standalone test designed to verify the subject without `{test}`",
            "The supervising agent must still check that the code fulfills each applicable requirement",
            "obligations, relevant input classes, condition combinations, state transitions, boundaries, and failure cases no test runs and asserts",
            "A test may be omitted only for code with no logic of its own, or code that needs network services, real time, or process-wide state no project test sets up",
            "an obligation that a value stays unchanged, distinct, or present always needs a test",
            "An example's review checks that tests' setup and assertions cover its scenario and each expected outcome",
            "One acknowledged gap does not excuse others",
        ],
    );
    assert_phrases(
        "habeas-evidence",
        &[
            "A false rationale names one of the gaps listed in \"What the review checks\" in the habeas-requirements skill",
        ],
    );
    // The three outcomes and the documented-gap convention; habeas-evidence is
    // the home of FIXME judgments.
    assert_phrases(
        "habeas-evidence",
        &[
            "supporting information is missing, sources do not support the subject, or there is a gap that no `{fixme}` reference acknowledges",
            "| false judgment | read the rationale",
            "A FIXME judgment, such as `{\"FIXME\": [\"rust-lang/rust#123\"]}`, means `{fixme}` references to the definition acknowledge every remaining gap",
            "Validation accepts it like `true` when all other checks pass",
            "// :github: rust-lang/rust#123",
            "A plain `FIXME` or `TODO` comment does not count",
        ],
    );
    assert_phrases(
        "habeas-requirements",
        &["To defer a requirement gap the user agrees to, use `{fixme}`"],
    );
    // Roots get `{impl}`, tests `{test}`, and `{cite}` only for related code.
    assert_text(
        "choosing references",
        &section(skill_md("habeas-requirements"), "## Choosing references"),
        &[
            "1. A test designed to verify it gets `{test}` in a comment belonging to that test source item",
            "Mark roots for stated structural obligations with `{impl}`",
            "`{cite}` implements nothing. For source items outside the book, citation reviews check project citations' roles and built-ins' stated criteria",
            "fence outside a requirement or example opts a book passage into concordance review",
            "its claims must be supported by the cited declarations",
            "The outermost eligible fence groups nested commentary citations into one review",
        ],
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &["`{test}` on tests and `{impl}` on roots for stated structural obligations"],
    );
    // Interacting requirements, and a citation alone is not an explanation.
    assert_phrases(
        "habeas-requirements",
        &[
            "If a test verifies behavior that follows from several requirements together, mark it `{test}` for each obligation it checks and add fenced commentary saying how they combine",
            "a reference alone would not say why `^C` is accepted",
        ],
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &[
            "Where one test verifies several requirements, mark each with `{test}` and explain how they combine",
        ],
    );
}

// {test}`requirements.cli.behavior_review_guidance`
// {test}`requirements.cli.internal_detail_guidance`
// {test}`requirements.references.procedure`
// {test}`requirements.references.structural_markers`
#[test]
fn bundled_skills_mark_roots_without_requiring_helper_bookkeeping() {
    const ROOT: &str = "A *root* is an item that carries out part of a requirement and that no other `{impl}` item for it reaches";
    // habeas-requirements is the home of roots: reach goes downward only.
    assert_text_in_order(
        "choosing references",
        &section(skill_md("habeas-requirements"), "## Choosing references"),
        &[
            "what an item calls, the types it uses, and the trait methods it calls, transitively",
            "Callers don't count",
            ROOT,
            "Roots are per requirement",
            "Helpers the test calls need nothing",
            "Leave what a marked root reaches unmarked",
            "Don't remove an existing `{impl}` from code a root reaches unless the user asks",
        ],
    );
    assert_text(
        "requirements gotchas",
        &section(skill_md("habeas-requirements"), "## Gotchas"),
        &[
            "every runnable test needs a `{test}` reference",
            "Ordinary functions, types, trait methods, and test helpers need no individual book connection",
            "Recorded reads track evidence freshness; they do not satisfy a separate obligation to index every Rust item",
        ],
    );
    assert_text(
        "test and example references",
        &section(
            skill_md("habeas-evidence"),
            "### Missing test and example references",
        ),
        &[
            "needs a `{test}` reference",
            "A Cargo example needs to `{cite}` a named example in the book",
            "without Git-history grace periods or unreferenced-item warnings",
        ],
    );
    assert_phrases(
        "habeas-evidence",
        &[
            "| rationale identifies an unmarked standalone test | add `{test}` for the requirement or example it verifies",
        ],
    );
    for name in [
        "habeas",
        "habeas-evidence",
        "habeas-requirements",
        "habeas-bootstrap-requirements",
    ] {
        assert!(!bundled_skill(name).contains("status --coverage"), "{name}");
    }
    // The other skills refer to the definition of a root rather than restate it.
    for name in SKILLS
        .into_iter()
        .filter(|name| *name != "habeas-requirements")
    {
        assert!(!bundled_skill(name).contains(ROOT), "{name} restates roots");
    }
}

// {test}`requirements.cli.flip_guidance`
#[test]
fn bundled_skills_treat_disagreeing_assessments_as_findings() {
    const GOAL: &str = "The goal is that independent assessments of the same subject reach the same determination, because the requirement, code, and tests leave no gap a careful reviewer could find and no reading a careful reviewer could take differently";
    // habeas-evidence is the home: the goal leads and the procedure follows.
    assert_text_in_order(
        "disagreeing assessments",
        &section(skill_md("habeas-evidence"), "## Disagreeing assessments"),
        &[
            GOAL,
            "Assessments that disagree are findings against that goal",
            "Read both assessments",
            "Decide whether one found a real gap or the requirement text admits more than one reading",
            "Fix the source or tests, or tighten the requirement text through habeas-requirements steps 3 to 5",
        ],
    );
    // Never re-run for a different determination; a change to agreed text is
    // reviewed with the user, then explained in its commit message.
    assert_text_in_order(
        "rules",
        &section(skill_md("habeas-evidence"), "## Rules"),
        &[
            "Never re-run an assessment to get a different result",
            "Fix the source, tests, references, or requirement text instead",
            "A change to agreed requirement text, even a rewording, goes through habeas-requirements steps 3 to 5 (subagent review, the user's agreement, commit) first",
            "Then give the reason, and the rationale that prompted it, in the message of the commit that makes it, describing the change relative to the prior commit rather than the drafts that led to it",
        ],
    );
    assert_phrases(
        "habeas-requirements",
        &[
            "For a change to agreed text, the message gives the reason and the rationale that prompted it, relative to the prior commit (habeas-evidence, \"Rules\")",
        ],
    );
    // The other skills point to it rather than restate it.
    assert_phrases(
        "habeas-requirements",
        &["When assessments disagree, follow its \"Disagreeing assessments\""],
    );
    assert_phrases(
        "habeas-bootstrap-requirements",
        &["follow \"Disagreeing assessments\" in the habeas-evidence skill"],
    );
    assert_text(
        "habeas gotchas",
        &section(skill_md("habeas"), "## Gotchas"),
        &[
            "When assessments of the same subject disagree, follow \"Disagreeing assessments\" in the habeas-evidence skill",
        ],
    );
    let (_, last) = workflow_steps("habeas-refactor").pop().unwrap();
    assert_text(
        "habeas-refactor's last step",
        &last,
        &[
            "following the habeas-evidence skill, and if assessments disagree, its \"Disagreeing assessments\"",
        ],
    );
    for name in SKILLS.into_iter().filter(|name| *name != "habeas-evidence") {
        assert!(
            !bundled_skill(name).contains(GOAL),
            "{name} restates the goal"
        );
    }
    // No skill keeps a separate log of requirement changes.
    for name in SKILLS {
        assert!(
            !bundled_skill(name).contains("audit log"),
            "{name} mentions an audit log"
        );
    }
}

/// The habeas skill's reference on distributed requirements, raw.
// {cite}`habeas:util`
fn distributed_reference() -> &'static str {
    skill_file("habeas", "references/distributed-requirements.md")
}

// {test}`requirements.cli.distributed_guidance`
// {test}`requirements.cli.behavior_review_guidance`
#[test]
fn bundled_skills_explain_distributed_requirements() {
    assert_phrases(
        "habeas",
        &[
            "read [references/distributed-requirements.md](references/distributed-requirements.md) before drafting it",
        ],
    );
    // What they are, the two query kinds, and each query's keys.
    assert_text_in_order(
        "distributed requirements",
        &collapse(distributed_reference()),
        &[
            "# Distributed requirements",
            "A distributed requirement instead declares queries that find its sites, and Habeas reviews each site separately",
            "## Queries",
            "`:::{sites} <name>` selects the places the obligation applies",
            "`:::{violations} <name>` selects constructs likely to break it",
            "Each needs `within: <site query>`",
            "Each body has these keys: `language`",
            "`within`, required for violation queries; and `match` and `no_match` snippet lists",
            "Each site-query match makes a site: the innermost outline node containing the match",
            "Matches from several queries on the same node produce one site",
            "A violation belongs to the innermost containing site of its `within` query",
            "original text of files included in reference discovery",
            "Review changes to matches when upgrading `ast-grep-config`",
            "badge with each query's kind and name above its code block",
        ],
    );
    assert_text(
        "distributed query contract",
        &collapse(distributed_reference()),
        &[
            "one fenced `yaml` block and a name unique within the requirement",
            "`css`, `markdown`, `toml`, or `yaml`",
            "optional `paths` and `exclude`, lists of project-relative files or directories",
            "an ast-grep `rule`, with optional `utils` and `constraints`",
            "A violation belongs to the innermost containing site of its `within` query",
            "Don't reference the distributed requirement from a site just because it is a site",
            "A site review reads its site, which covers it for Rust item coverage",
            "`habeas author --all` authors a site review for each site",
            "`habeas coverage` runs every snippet",
            "Query directives belong inside a requirement",
            "a single identifier",
            "invalid YAML",
            "unknown query keys",
            "a nonexistent site query",
            "unique across both query kinds",
            "`within` belongs only to violation queries",
            "unsupported languages",
            "rules that cannot compile",
            "empty `match` or `no_match` lists",
            "snippets that fail to parse or have the wrong match result",
            "violation queries without a site query",
            "only matches inside that query's sites count",
            "`match` snippets for what it selects",
            "`no_match` snippets for nearby code it must not select",
            "a site query that matches nothing in the project",
        ],
    );
}

// {test}`requirements.cli.distributed_guidance.when`
#[test]
// {test}`requirements.cli.distributed_guidance`
fn bundled_skills_make_a_requirement_distributed_only_for_per_site_obligations() {
    assert_text(
        "Do list",
        &section(distributed_reference(), "## Do"),
        &[
            "Make a requirement distributed only when its obligation applies on its own at each site; when particular code carries out the requirement as a whole, use `{impl}` there.",
            "Separate obligations each site upholds from obligations particular code carries out, and mark that code `{impl}`.",
        ],
    );
}

// {test}`requirements.cli.distributed_guidance.queries`
#[test]
fn bundled_skills_direct_exact_site_queries_violation_queries_and_snippets() {
    assert_text(
        "Do list",
        &section(distributed_reference(), "## Do"),
        &[
            "check that the site queries select every place the obligation applies and no others",
            "Write a violation query, with `within` naming the site query, for every kind of construct that could break the obligation",
            "Give every query `match` and `no_match` snippets that test its conditions",
            "This applies to violation queries too.",
        ],
    );
}

// {test}`requirements.cli.distributed_guidance.site_text`
#[test]
fn bundled_skills_describe_sites_as_queries_select_them_with_checkable_obligations() {
    assert_text(
        "Do list",
        &section(distributed_reference(), "## Do"),
        &[
            "Describe sites exactly as the site queries select them. When a query relies on a convention, such as how a variable is named, state the convention as an obligation",
        ],
    );
    assert_text(
        "Don't list",
        &section(distributed_reference(), "## Don't"),
        &[
            "Don't describe sites more broadly than the queries select",
            "Don't state a per-site obligation that a reviewer cannot check from the site and the helpers it calls",
        ],
    );
}

// {test}`requirements.cli.distributed_guidance.reviews`
// {test}`requirements.references.procedure`
#[test]
fn bundled_skills_explain_site_references_and_site_reviews() {
    assert_text(
        "Do list",
        &section(distributed_reference(), "## Do"),
        &["Let `habeas author --all` author the site reviews."],
    );
    assert_text(
        "Don't list",
        &section(distributed_reference(), "## Don't"),
        &[
            "Don't reference the distributed requirement from a site just because it is a site; sites need none.",
            "Don't re-run a false site review for a different result; fix the site, or tighten the queries or the text",
        ],
    );
    assert_text(
        "distributed review",
        &section(distributed_reference(), "## Review"),
        &["`habeas author --all` authors a site review for each site"],
    );
    assert_text_in_order(
        "site reviews",
        &section(
            skill_file("habeas-evidence", "references/reviews.md"),
            "## Site reviews",
        ),
        &[
            "authored by `habeas author --all`",
            "1. If it does apply, fix the code at the site.",
            "2. If the site should not be covered, narrow the site query or tighten the text describing sites; if the obligation's text admits a reading under which the site fails, tighten that text",
            "take them through habeas-requirements steps 3 to 5",
        ],
    );
}

// {test}`requirements.cli.distributed_guidance.lists`
#[test]
fn bundled_skills_give_distributed_guidance_as_do_and_dont_lists() {
    let reference = distributed_reference();
    for (heading, prefix) in [("## Do", "- "), ("## Don't", "- Don't ")] {
        let (_, rest) = reference.split_once(&format!("\n{heading}\n")).unwrap();
        let list = rest.split("\n## ").next().unwrap();
        let items = list
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect::<Vec<_>>();
        assert!(items.len() >= 2, "{heading}");
        for item in &items {
            assert!(item.starts_with(prefix), "{heading}: {item}");
            if heading == "## Do" {
                assert!(!item.starts_with("- Don't "), "{heading}: {item}");
            }
        }
    }
    assert_text(
        "Do list",
        &section(reference, "## Do"),
        &[
            "- Make a requirement distributed only when",
            "- Separate obligations each site upholds",
            "- Write a violation query",
            "- Give every query `match` and `no_match` snippets",
            "check that the site queries select every place the obligation applies and no others",
            "- Describe sites exactly as the site queries select them",
            "- Let `habeas author --all` author the site reviews.",
        ],
    );
    assert_text(
        "Don't list",
        &section(reference, "## Don't"),
        &[
            "- Don't describe sites more broadly",
            "- Don't state a per-site obligation",
            "- Don't reference the distributed requirement from a site",
            "- Don't re-run a false site review for a different result",
        ],
    );
}

// {test}`requirements.cli.distributed_guidance.bootstrap`
#[test]
fn bootstrap_skill_proposes_distributed_requirements_for_conventions() {
    assert_text(
        "proposing requirements",
        &section(
            skill_md("habeas-bootstrap-requirements"),
            "## Proposing requirements",
        ),
        &["propose a distributed requirement instead of marking each site `{impl}`"],
    );
}

// {test}`requirements.cli.refactor_skill`
#[test]
fn the_refactor_skill_is_used_for_moves_and_requirement_renames() {
    let description = description("habeas-refactor");
    for phrase in [
        "Use when a change moves code, tests, or requirements in a Habeas project to another file, chapter, or outline node",
        "splitting or merging modules or chapters",
        "moving or renaming a requirement",
        "so that evidence whose content is unchanged is not invalidated",
    ] {
        assert!(description.contains(phrase), "{phrase}");
    }
}

// {test}`requirements.authoring.batch.skills`
// {test}`requirements.authoring.batch`
// {test}`requirements.cli.refactor_skill.workflow`
#[test]
fn the_refactor_skill_moves_first_then_updates_evidence_with_habeas_refactor() {
    assert!(skill_md("habeas-refactor").contains("Never edit evidence files by hand"));
    assert_in_order(
        "habeas-refactor",
        &[
            "Make the move with your own edits",
            "Change nothing else in this step",
            "`habeas refactor --dry-run` with one `--map <old>=<new>` for every moved file or directory, node, and definition name",
            "Review the report",
            "lists the records it updates, with each code span in their rationales that still mentions an old path",
            "lists records a mapping affects that fail a check",
            "Run the same command without `--dry-run`",
            "`habeas status`. Only the records the report left unchanged",
            "Commit the move, the rewritten references, and the `evidence/` changes together, before any change to behavior or text",
            "Next, reassess what remains stale with `habeas author --all`, following the habeas-evidence skill",
        ],
    );
}

// {test}`requirements.cli.refactor_skill.limits`
#[test]
fn the_refactor_skill_never_hand_edits_evidence_and_a_rename_is_not_a_move() {
    assert_text(
        "refactor gotchas",
        &section(skill_md("habeas-refactor"), "## Gotchas"),
        &[
            "Never edit evidence files by hand to follow a move",
            "A rename is not a move. Renaming a function, type, or other item changes its code",
            "its evidence needs reassessment",
            "Editing moved code or text in the same step leaves every record that read it stale",
        ],
    );
}

// {test}`requirements.authoring.configuration_precedence.credentials`
// {test}`requirements.authoring.configuration_precedence.openai`
// {test}`requirements.authoring.provider`
// {test}`requirements.authoring.rig_configuration_mapping`
// {test}`requirements.authoring.usage_requests`
// {test}`requirements.authoring.configuration_storage`
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.configuration_precedence`
// {test}`requirements.authoring.cache_checkpoints`
#[test]
fn openai_responses_replays_tool_calls_and_records_usage() {
    fn assert_no_checkpoints(value: &Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    assert!(
                        !matches!(key.as_str(), "cachePoint" | "cache_control"),
                        "explicit cache checkpoint: {key}"
                    );
                    if key == "type" {
                        assert!(
                            !matches!(value.as_str(), Some("cache_point" | "cache_checkpoint")),
                            "explicit cache checkpoint block: {value}"
                        );
                    }
                    assert_no_checkpoints(value);
                }
            }
            Value::Array(values) => {
                for value in values {
                    assert_no_checkpoints(value);
                }
            }
            _ => {}
        }
    }

    let response = |id: &str, name: &str, arguments: Value| {
        json!({
            "id": format!("resp_{id}"), "object":"response", "status":"completed",
            "model":"fixture-openai", "output":[{
                "type":"function_call", "id":format!("fc_{id}"), "call_id":id,
                "name":name, "arguments":arguments.to_string(), "status":"completed"
            }],
            "usage":{"input_tokens":11,"output_tokens":7,"total_tokens":18,
                "input_tokens_details":{"cached_tokens":3},
                "output_tokens_details":{"reasoning_tokens":2}}
        })
    };
    let server = Server::start(vec![
        response(
            "read",
            "read_node",
            json!({"path":"extra.txt","location":"line@36a3bca8a276"}),
        ),
        response(
            "submit",
            "submit_result",
            json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"Missing implementation."}]}}),
        ),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    fs::write(fixture.config.join("habeas/config.toml"), format!(
        "version = 1\n[authoring]\ndefault = 'mock'\n[authoring.configs.mock]\nbackend = 'openai'\nmodel = 'fixture-openai'\npolicy = 'once'\nendpoint = '{}'\napi_key_env = 'HABEAS_TEST_MODEL_KEY'\n[authoring.configs.mock.options]\nmax_output_tokens = 1024\nreasoning = {{ effort = 'low' }}\n", server.endpoint)).unwrap();
    let output = fixture.run(&["author-evidence", SUBJECT]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(request.headers.starts_with("POST /responses HTTP/1.1\r\n"));
        assert!(request.headers.contains(&format!("Bearer {AUTH}")));
        assert_eq!(request.body["model"], "fixture-openai");
        assert_eq!(request.body["max_output_tokens"], 1024);
        assert_eq!(request.body["reasoning"]["effort"], "low");
        assert_eq!(request.body["tools"].as_array().unwrap().len(), 12);
        assert_no_checkpoints(&request.body);
    }
    assert!(
        !requests[0].body["instructions"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        requests[0].body["instructions"],
        requests[1].body["instructions"]
    );
    assert_eq!(requests[0].body["tools"], requests[1].body["tools"]);
    let initial_input = requests[0].body["input"].as_array().unwrap();
    let history = requests[1].body["input"].as_array().unwrap();
    assert_eq!(history.len(), initial_input.len() + 2);
    assert_eq!(&history[..initial_input.len()], initial_input.as_slice());
    assert_eq!(history[initial_input.len()]["type"], "function_call");
    assert_eq!(history[initial_input.len()]["call_id"], "read");
    assert_eq!(
        history[initial_input.len() + 1]["type"],
        "function_call_output"
    );
    assert_eq!(history[initial_input.len() + 1]["call_id"], "read");
    let usage = fixture.usage();
    assert_eq!(usage["backend"], "openai");
    assert_eq!(usage["outcome"], "completed");
    assert_eq!(usage["provider_usage"]["attempts"], 3);
    assert_eq!(usage["provider_usage"]["input_tokens"]["reported"], 22);
    assert_eq!(usage["provider_usage"]["output_tokens"]["reported"], 14);
    assert_eq!(
        usage["provider_usage"]["cached_input_tokens"]["reported"],
        6
    );
    assert_eq!(usage["provider_usage"]["reasoning_tokens"]["reported"], 4);
    assert!(!usage.to_string().contains(AUTH));
}

// {test}`requirements.authoring.openai_defaults`
// {test}`requirements.authoring.credentials`
// {test}`requirements.authoring.adaptive`
#[test]
fn openai_key_only_profile_defaults_to_sol_and_accepts_overrides() {
    mock_server_waits_for_remaining_request_headers();
    for (extra, model, effort, max_tokens) in [
        ("", "gpt-6.1-sol", "low", 16_384),
        ("model = 'gpt-6-luna'\n", "gpt-6-luna", "low", 16_384),
        (
            "model = 'gpt-6-luna'\n[authoring.configs.api.options]\nmax_output_tokens = 8192\n[authoring.configs.api.options.reasoning]\neffort = 'medium'\n",
            "gpt-6-luna",
            "medium",
            8192,
        ),
    ] {
        let submit = json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"Fixture assessment."}]});
        let server = Server::start(vec![json!({
            "id":"resp_submit", "object":"response", "status":"completed",
            "model":model, "output":[{
                "type":"function_call", "id":"fc_submit", "call_id":"submit",
                "name":"submit_result", "arguments":json!({"result":submit}).to_string(), "status":"completed"
            }],
            "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}
        })]);
        let fixture = Fixture::new(&server.endpoint);
        // Only the endpoint is fixture-specific; policy/concurrency/model are optional.
        fs::write(fixture.config.join("habeas/config.toml"), format!(
            "version = 1\n[authoring]\ndefault = 'api'\n[authoring.configs.api]\nbackend = 'openai'\napi_key = '{AUTH}'\nendpoint = '{}'\n{extra}", server.endpoint)).unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].body["model"], model);
        assert_eq!(requests[0].body["reasoning"]["effort"], effort);
        assert_eq!(requests[0].body["max_output_tokens"], max_tokens);
        assert!(requests[0].headers.contains(&format!("Bearer {AUTH}")));
        let usage = fixture.usage();
        assert_eq!(usage["model"], model);
        assert_eq!(usage["policy"], "once");
        assert!(!usage.to_string().contains(AUTH));
    }
}

// {cite}`habeas:util`
fn mock_server_waits_for_remaining_request_headers() {
    let server = Server::start(vec![json!({"ok":true})]);
    let mut client =
        std::net::TcpStream::connect(server.endpoint.trim_start_matches("http://")).unwrap();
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
    client.write_all(b"Content-Length: 2\r\n\r\n{}").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body, json!({}));
}

// {test}`requirements.authoring.configuration_precedence.credentials`
// {test}`requirements.authoring.adaptive.configuration`
// {test}`requirements.authoring.adaptive.acknowledgments`
// {test}`requirements.authoring.adaptive.confirmation`
// {test}`requirements.authoring.adaptive.independence`
// {test}`requirements.authoring.adaptive.usage`
// {test}`requirements.authoring.adaptive`
// {test}`requirements.authoring.openai_defaults`
// {test}`requirements.authoring.policy`
#[test]
// {test}`requirements.authoring.usage_storage`
// {test}`requirements.authoring.confirmation`
fn adaptive_routes_fresh_assessments_and_records_each_model() {
    let response = |arguments: Value| {
        json!({
            "id":"resp_submit", "object":"response", "status":"completed",
            "model":"mock", "output":[{
                "type":"function_call", "id":"fc_submit", "call_id":"submit",
                "name":"submit_result", "arguments":json!({"result":arguments}).to_string(), "status":"completed"
            }], "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}
        })
    };
    for (existing_fixme, first, policy, expected_models, reason) in [
        (
            false,
            json!({"status":"success","rationale":"Good."}),
            "",
            vec!["gpt-5.4-mini"],
            None,
        ),
        (
            false,
            json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"MINI_ONLY_RATIONALE_SENTINEL"}]}),
            "",
            vec!["gpt-5.4-mini", "gpt-6.1-sol"],
            Some("mini_false"),
        ),
        (
            false,
            json!({"status":"acknowledged_gap","entries":["Gap"],"rationale":"MINI_ONLY_RATIONALE_SENTINEL"}),
            "",
            vec!["gpt-5.4-mini", "gpt-6.1-sol"],
            Some("mini_fixme"),
        ),
        (
            false,
            Value::Null,
            "",
            vec!["gpt-5.4-mini", "gpt-6.1-sol"],
            Some("mini_assessment_failed"),
        ),
        (
            true,
            json!({"status":"success","rationale":"Good."}),
            "",
            vec!["gpt-6.1-sol"],
            Some("existing_fixme"),
        ),
        (
            false,
            json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Check this.","rationale":"MINI_ONLY_RATIONALE_SENTINEL"}]}),
            "policy = 'confirm'\n",
            vec!["gpt-5.4-mini", "gpt-6.1-sol", "gpt-5.4-mini"],
            Some("mini_false"),
        ),
        (
            false,
            json!({"status":"success","rationale":"FIRST_AGREEMENT_RATIONALE"}),
            "policy = 'confirm'\n",
            vec!["gpt-5.4-mini", "gpt-5.4-mini"],
            None,
        ),
    ] {
        let exhaust_reminder = first.is_null();
        let mut replies = if exhaust_reminder {
            // Two prose-only responses exhaust the submission reminder.
            vec![
                json!({"id":"refused","object":"response","status":"completed","model":"mock",
                "output":[{"type":"message","id":"msg","role":"assistant","status":"completed",
                           "content":[{"type":"output_text","text":"Cannot assess.","annotations":[]}]}],
                "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}});
                2
            ]
        } else {
            vec![response(first)]
        };
        for _ in 1..expected_models.len() {
            replies.push(response(json!({"status":"success","rationale":"Good."})));
        }
        let server = Server::start(replies);
        let fixture = Fixture::new(&server.endpoint);
        if !existing_fixme {
            fs::write(fixture.project.join("src/lib.rs"), "// {impl}`requirements.ready`\npub fn ready() {}\n// {test}`requirements.ready`\nfn ready_test() {}\n// A plain FIXME is not an acknowledgment.\n").unwrap();
        }
        fs::write(fixture.config.join("habeas/config.toml"), format!(
            "version = 1\n[authoring]\ndefault = 'api'\n[authoring.configs.api]\nbackend = 'openai'\nmodel = 'adaptive'\n{policy}endpoint = '{}'\napi_key_env = 'HABEAS_TEST_MODEL_KEY'\n[authoring.configs.api.options]\nmax_output_tokens = 8192\nreasoning = {{ effort = 'medium' }}\n", server.endpoint)).unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut requests = server.finish();
        if exhaust_reminder {
            let reminder = requests.remove(1);
            assert_eq!(reminder.body["model"], "gpt-5.4-mini");
            assert!(reminder.body["input"].to_string().contains("exactly once"));
        }
        assert_eq!(
            requests
                .iter()
                .map(|r| r.body["model"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected_models
        );
        for request in &requests {
            assert!(
                request
                    .headers
                    .to_lowercase()
                    .contains(&format!("authorization: bearer {}", AUTH.to_lowercase()))
            );
            assert!(
                !request
                    .body
                    .to_string()
                    .contains("MINI_ONLY_RATIONALE_SENTINEL")
            );
            assert_eq!(
                request.body["input"].as_array().unwrap().len(),
                1,
                "fresh conversation"
            );
            assert_eq!(request.body["input"][0]["role"], "user");
            assert_eq!(request.body["reasoning"]["effort"], "medium");
            assert_eq!(request.body["max_output_tokens"], 8192);
        }
        let evidence = common::subject_record(&fixture.evidence);
        assert_eq!(evidence["determination"], true);
        assert!(
            !evidence
                .to_string()
                .contains("MINI_ONLY_RATIONALE_SENTINEL")
        );
        for intermediate in ["Fix the reported gap.", "Check this.", "\"Gap\""] {
            assert!(!evidence.to_string().contains(intermediate), "{evidence}");
        }
        if reason.is_some() {
            assert_eq!(
                evidence["criteria"]["behavioral"]["output"],
                json!({"status":"success","rationale":"Good."})
            );
        }

        if !policy.is_empty() && reason.is_none() {
            assert_eq!(
                evidence["criteria"]["behavioral"]["output"]["rationale"],
                "FIRST_AGREEMENT_RATIONALE"
            );
        }
        let logs: Vec<Value> = fs::read_dir(fixture.state.join("habeas/authoring/usage"))
            .unwrap()
            .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
            .collect();
        let expected_policy = if policy.is_empty() { "once" } else { "confirm" };
        assert!(
            logs.iter().all(|log| log["policy"] == expected_policy),
            "{logs:?}"
        );
        let parent = logs
            .iter()
            .find(|log| log["subject"] == SUBJECT && log["model"] == "adaptive")
            .unwrap();
        assert_eq!(parent["routing_reason"].as_str(), reason);
        assert!(!parent["attempts"].as_array().unwrap().is_empty());
        let actual: Vec<_> = logs
            .iter()
            .filter(|log| log["model"] != "adaptive")
            .collect();
        assert_eq!(actual.len(), expected_models.len());
        let ids: std::collections::BTreeSet<_> = actual
            .iter()
            .map(|log| log["run_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), actual.len());
        let links: Vec<_> = parent["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for id in ids {
            let path = fixture
                .state
                .join("habeas/authoring/usage")
                .join(format!("{id}.json"));
            assert!(links.iter().any(|link| std::path::Path::new(link) == path));
            let linked: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(linked["run_id"], id);
            assert!(actual.iter().any(|log| **log == linked));
        }
        let mut recorded_models = actual
            .iter()
            .map(|log| log["model"].as_str().unwrap())
            .collect::<Vec<_>>();
        let mut expected_sorted = expected_models.clone();
        recorded_models.sort();
        expected_sorted.sort();
        assert_eq!(recorded_models, expected_sorted);
        for model in expected_models {
            let attempts = if exhaust_reminder && model == "gpt-5.4-mini" {
                3
            } else {
                2
            };
            assert!(
                logs.iter()
                    .any(|log| log["model"] == model
                        && log["provider_usage"]["attempts"] == attempts)
            );
        }
    }
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.adaptive.confirmation`
// {test}`requirements.authoring.adaptive.independence`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.adaptive`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.policy`
#[test]
// {test}`requirements.authoring.confirmation`
fn adaptive_sol_failure_is_final_and_confirm_selects_the_failed_assessment() {
    let response = |name: &str, arguments: Value| {
        json!({
            "id":"resp", "object":"response", "status":"completed", "model":"mock",
            "output":[{"type":"function_call", "id":"fc", "call_id":"call", "name":name,
                "arguments":arguments.to_string(), "status":"completed"}],
            "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}
        })
    };
    let assert_policy = |fixture: &Fixture, expected: &str| {
        for path in fs::read_dir(fixture.state.join("habeas/authoring/usage")).unwrap() {
            let log: Value =
                serde_json::from_slice(&fs::read(path.unwrap().path()).unwrap()).unwrap();
            assert_eq!(log["policy"], expected);
        }
    };
    let good = response(
        "submit_result",
        json!({"result":{"status":"success","rationale":"Good."}}),
    );
    let bad = response(
        "submit_result",
        json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"Gap."}]}}),
    );
    for confirm in [false, true] {
        let replies = if confirm {
            vec![good.clone(), bad.clone(), bad.clone()]
        } else {
            vec![
                bad.clone(),
                response("submit_result", json!({"result":{"invalid":true}})),
            ]
        };
        let server = Server::start(replies);
        let fixture = Fixture::new(&server.endpoint);
        fs::write(fixture.project.join("src/lib.rs"), "// {impl}`requirements.ready`\npub fn ready() {}\n// {test}`requirements.ready`\nfn ready_test() {}\n").unwrap();
        fs::write(fixture.config.join("habeas/config.toml"), format!(
            "version = 1\n[authoring]\ndefault = 'api'\n[authoring.configs.api]\nbackend = 'openai'\nmodel = 'adaptive'\nendpoint = '{}'\napi_key_env = 'HABEAS_TEST_MODEL_KEY'\n", server.endpoint)).unwrap();
        let output = if confirm {
            fixture.run(&["author", SUBJECT, "--policy", "confirm"])
        } else {
            fixture.run(&["author", SUBJECT])
        };
        let requests = server.finish();
        assert_policy(&fixture, if confirm { "confirm" } else { "once" });
        let models: Vec<_> = requests
            .iter()
            .map(|r| r.body["model"].as_str().unwrap())
            .collect();
        if confirm {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(models, ["gpt-5.4-mini", "gpt-5.4-mini", "gpt-6.1-sol"]);
            let evidence: Value =
                serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
            assert_eq!(evidence["determination"], false);
            assert!(
                evidence["rationale"]
                    .as_str()
                    .unwrap()
                    .contains("assessments disagreed")
            );
        } else {
            assert!(!output.status.success());
            assert_eq!(models, ["gpt-5.4-mini", "gpt-6.1-sol"]);
            assert_eq!(
                fs::read_to_string(&fixture.evidence).unwrap(),
                fixture.original
            );
        }
    }
    for policy in ["once", "confirm"] {
        let server = Server::start(vec![
            response(
                "submit_result",
                json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"Mini found a gap."}]}}),
            ),
            response(
                "submit_result",
                json!({"result":{"status":"failed","corrections":[{"kind":"manual","instruction":"Fix the reported gap.","rationale":"Sol confirms the gap."}]}}),
            ),
        ]);
        let fixture = Fixture::new(&server.endpoint);
        configure_adaptive_fixture(&fixture, &server.endpoint);
        let output = fixture.run(&["author", SUBJECT, "--policy", policy]);
        assert!(output.status.success(), "{output:?}");
        assert_policy(&fixture, policy);
        let requests = server.finish();
        assert_eq!(
            requests
                .iter()
                .map(|request| request.body["model"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["gpt-5.4-mini", "gpt-6.1-sol"]
        );
        let evidence: Value =
            serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(evidence["determination"], false);
        assert!(
            evidence["rationale"]
                .as_str()
                .unwrap()
                .ends_with("Sol confirms the gap.")
        );
    }
}

// {test}`requirements.authoring.corrections.apply.selection`
// {test}`requirements.authoring.corrections.apply`
#[test]
fn adaptive_corrections_only_edit_sources_for_the_selected_attempt() {
    let response = |name: &str, arguments: Value| {
        json!({
            "id":"resp", "object":"response", "status":"completed", "model":"mock",
            "output":[{"type":"function_call", "id":"fc", "call_id":"call", "name":name,
                       "arguments":arguments.to_string(), "status":"completed"}],
            "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}
        })
    };
    let read = |item| response("read_node", json!({"path":"src/lib.rs", "location":item}));
    let fix = |item| {
        response(
            "submit_result",
            json!({"result":{"status":"failed","corrections":[{
                "kind":"add_reference","role":"test","file":"src/lib.rs","selector":item,"rationale":"This function tests readiness."
            }]}}),
        )
    };
    let success = || {
        response(
            "submit_result",
            json!({"result":{"status":"success","rationale":"The tests cover readiness."}}),
        )
    };
    for outcome in ["success", "negative", "failed submission"] {
        let sol_adds_marker = outcome == "negative";
        let mut replies = vec![read("fn[a]"), fix("fn[a]"), read("fn[b]")];
        if sol_adds_marker {
            replies.extend([fix("fn[b]"), success()]); // fresh mini reassesses the edited source
        } else if outcome == "failed submission" {
            replies.extend([
                response("submit_result", json!({"result":{"status":"unknown"}})),
                response("submit_result", json!({"result":{"status":"unknown"}})),
            ]);
        } else {
            replies.push(success());
        }
        let server = Server::start(replies);
        let fixture = Fixture::new(&server.endpoint);
        configure_adaptive_fixture(&fixture, &server.endpoint);
        let source = fixture.project.join("src/lib.rs");
        let original = "fn a() { assert!(ready()); }\nfn b() { assert!(ready()); }\n";
        fs::write(&source, original).unwrap();
        let output = fixture.run(&["author", SUBJECT, "--policy", "once"]);
        assert_eq!(
            output.status.success(),
            outcome != "failed submission",
            "{output:?}"
        );
        let requests = server.finish();
        let models: Vec<_> = requests
            .iter()
            .map(|r| r.body["model"].as_str().unwrap())
            .collect();
        let mut expected_models =
            vec!["gpt-5.4-mini", "gpt-5.4-mini", "gpt-6.1-sol", "gpt-6.1-sol"];
        if outcome == "failed submission" {
            expected_models.push("gpt-6.1-sol");
        }
        let expected_source = if sol_adds_marker {
            expected_models.push("gpt-5.4-mini");
            original.replace("fn b()", "// {test}`requirements.ready`\nfn b()")
        } else {
            original.to_owned()
        };
        assert_eq!(models, expected_models);
        assert_eq!(fs::read_to_string(source).unwrap(), expected_source);
    }
}

// {cite}`habeas:util`
fn configure_adaptive_fixture(fixture: &Fixture, endpoint: &str) {
    fs::write(fixture.project.join("src/lib.rs"), "// {impl}`requirements.ready`\npub fn ready() {}\n// {test}`requirements.ready`\nfn ready_test() {}\n").unwrap();
    fs::write(fixture.config.join("habeas/config.toml"), format!(
        "version = 1\n[authoring]\ndefault = 'api'\n[authoring.configs.api]\nbackend = 'openai'\nmodel = 'adaptive'\nendpoint = '{endpoint}'\napi_key_env = 'HABEAS_TEST_MODEL_KEY'\n")).unwrap();
}

// {test}`requirements.authoring.adaptive.usage`
// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.adaptive`
#[test]
fn adaptive_preflight_and_provider_errors_never_attempt_sol() {
    for failure in [
        "credential",
        "mandatory",
        "storage",
        "provider",
        "connection",
    ] {
        let server = (failure == "provider").then(|| Server::start(vec![json!({
            "__http_status":401,"error":{"message":"fixture rejected credential","type":"invalid_request_error","code":"invalid_api_key"}
        })]));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = server
            .as_ref()
            .map(|s| s.endpoint.clone())
            .unwrap_or_else(|| format!("http://{}", listener.local_addr().unwrap()));
        let listener = if failure == "connection" {
            drop(listener);
            None
        } else {
            Some(listener)
        };
        let fixture = Fixture::new(&endpoint);
        configure_adaptive_fixture(&fixture, &endpoint);
        if failure == "mandatory" {
            fs::write(fixture.project.join(".gitignore"), "md/requirements.md\n").unwrap();
        }
        if failure == "storage" {
            fs::write(&fixture.state, "not a directory").unwrap();
        }
        let mut command = fixture.command();
        if failure == "credential" {
            command.env_remove("HABEAS_TEST_MODEL_KEY");
        }
        let output = command.args(["author", SUBJECT]).output().unwrap();
        assert!(!output.status.success(), "{failure}");
        assert_eq!(
            fs::read_to_string(&fixture.evidence).unwrap(),
            fixture.original
        );
        if let Some(server) = server {
            let requests = server.finish();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].body["model"], "gpt-5.4-mini");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("fixture rejected credential")
            );
            let logs: Vec<Value> = fs::read_dir(fixture.state.join("habeas/authoring/usage"))
                .unwrap()
                .map(|path| {
                    serde_json::from_slice(&fs::read(path.unwrap().path()).unwrap()).unwrap()
                })
                .collect();
            let mini = logs
                .iter()
                .find(|log| log["model"] == "gpt-5.4-mini")
                .unwrap();
            let parent = logs.iter().find(|log| log["model"] == "adaptive").unwrap();
            let attempt = fixture
                .state
                .join("habeas/authoring/usage")
                .join(format!("{}.json", mini["run_id"].as_str().unwrap()));
            assert!(
                parent["attempts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|path| std::path::Path::new(path.as_str().unwrap()) == attempt)
            );
        } else if let Some(listener) = listener {
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        }
        if let Ok(paths) = fs::read_dir(fixture.state.join("habeas/authoring/usage")) {
            for path in paths {
                let log: Value =
                    serde_json::from_slice(&fs::read(path.unwrap().path()).unwrap()).unwrap();
                assert_ne!(log["model"], "gpt-6.1-sol", "{failure}: {log}");
            }
        }
    }
}

// {test}`requirements.authoring.submission.acceptance`
// {test}`requirements.authoring.adaptive`
#[cfg(unix)]
#[test]
fn adaptive_cancellation_does_not_escalate_or_replace_evidence() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&endpoint);
    configure_adaptive_fixture(&fixture, &endpoint);
    let child = fixture
        .command()
        .args(["author", SUBJECT])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let _connection = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(Instant::now() < deadline, "no initial mini request");
        thread::sleep(Duration::from_millis(5));
    };
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancel"));
    assert_eq!(
        fs::read_to_string(&fixture.evidence).unwrap(),
        fixture.original
    );
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    for entry in fs::read_dir(fixture.state.join("habeas/authoring/usage")).unwrap() {
        let log: Value = serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
        assert_ne!(log["model"], "gpt-6.1-sol");
    }
}

// {test}`requirements.authoring.stale_inputs.roles`
// {test}`requirements.authoring.adaptive`
#[test]
// {test}`requirements.authoring.assessment_kind.independent_attempts`
fn adaptive_unsubmitted_conversation_escalates_with_the_same_precedent() {
    let empty = json!({"id":"resp","object":"response","status":"completed","model":"mock","output":[],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}});
    let good = json!({"id":"resp","object":"response","status":"completed","model":"mock","output":[{"type":"function_call","id":"fc","call_id":"call","name":"submit_result","arguments":json!({"result":{"status":"success","rationale":"Good."}}).to_string(),"status":"completed"}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}});
    let server = Server::start(vec![good.clone(), empty.clone(), empty, good]);
    let fixture = Fixture::new(&server.endpoint);
    configure_adaptive_fixture(&fixture, &server.endpoint);
    assert!(
        fixture
            .run(&["author", SUBJECT, "--policy", "once"])
            .status
            .success()
    );
    let file = fixture.project.join("src/lib.rs");
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("fn ready_test() {}", "fn ready_test() { ready(); }"),
    )
    .unwrap();
    let output = fixture.run(&["author", SUBJECT, "--policy", "once"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.finish();
    let requests = &requests[1..];
    let (system, subject) = opening(&requests[0].body);
    assert!(
        system.contains("Trust the previous judgment") && !system.contains("Testing criteria:")
    );
    for detail in ["Good.", "fn[ready_test]", "primary input contents"] {
        assert!(subject.contains(detail), "{subject}");
    }
    assert_eq!(opening(&requests[2].body), (system, subject));
    assert_eq!(
        requests
            .iter()
            .map(|r| r.body["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["gpt-5.4-mini", "gpt-5.4-mini", "gpt-6.1-sol"]
    );
    assert_eq!(requests[2].body["input"].as_array().unwrap().len(), 1);
    assert!(!requests[2].body.to_string().contains("Reminder:"));
}

// {test}`requirements.authoring.reassessment.paused`
// {test}`requirements.authoring.reassessment.assessment_kind`
// {test}`requirements.authoring.corrections.apply.deduplication`
// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.corrections.apply.selection`
// {test}`requirements.authoring.reassessment.iteration`
// {test}`requirements.authoring.reassessment.stdout`
// {test}`requirements.authoring.reassessment.unchanged`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.submission.stdout`
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.invocation`
// {test}`requirements.authoring.reporting`
// {test}`requirements.authoring.successive_references`
// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.corrections.coverage`
// {test}`requirements.authoring.corrections.rationale`
// {test}`requirements.authoring.corrections.apply`
// {test}`requirements.authoring.reassessment`
// {test}`requirements.authoring.persistence.corrections`
#[test]
fn corrections_replay_reference_only_mixed_and_regression_findings() {
    let add = |name: &str| json!({"kind":"add_reference","rationale":"The test asserts the expected page ID.","role":"test","file":"src/lib.rs","selector":format!("fn[{name}]")});
    let read = |name: &str| {
        reply(vec![call(
            "read",
            "read_node",
            json!({"path":"src/lib.rs","location":format!("fn[{name}]")}),
        )])
    };
    let fail = |corrections: Vec<Value>| {
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"failed","corrections":corrections}}),
        )])
    };
    let success = || {
        reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"success","rationale":"The referenced tests cover the requirement."}}),
        )])
    };
    let instruction = "Add a regression for an unknown page ID.";
    let manual = json!({"kind":"manual","instruction":instruction,"rationale":"An unknown page ID is unchecked."});
    let second_manual = json!({"kind":"manual","instruction":"Check the page boundary.","rationale":"The boundary behavior has no assertion."});
    let outside = json!({"kind":"add_reference","role":"test","file":"../outside.rs","selector":"fn[check]","rationale":"The selected test checks readiness."});
    for (case, responses, expected, markers) in [
        (
            "three-additions",
            vec![
                read("page_id"),
                fail(vec![add("page_id")]),
                read("empty_page"),
                fail(vec![add("empty_page")]),
                read("another_page"),
                fail(vec![add("another_page")]),
                success(),
            ],
            true,
            3,
        ),
        (
            "reference-only",
            vec![
                read("page_id"),
                fail(vec![add("page_id"), add("page_id")]),
                read("empty_page"),
                fail(vec![add("empty_page")]),
                success(),
            ],
            true,
            2,
        ),
        (
            "already present after reassessment",
            vec![
                read("page_id"),
                fail(vec![add("page_id")]),
                fail(vec![add("page_id")]),
            ],
            false,
            1,
        ),
        (
            "confirm-reassessment",
            vec![
                read("page_id"),
                fail(vec![add("page_id")]),
                success(),
                success(),
            ],
            true,
            1,
        ),
        (
            "mixed",
            vec![
                read("page_id"),
                read("empty_page"),
                fail(vec![
                    manual.clone(),
                    second_manual.clone(),
                    add("page_id"),
                    add("empty_page"),
                ]),
            ],
            false,
            2,
        ),
        (
            "inapplicable and valid",
            vec![
                read("page_id"),
                fail(vec![add("missing"), outside.clone(), add("page_id")]),
            ],
            false,
            1,
        ),
        (
            "file root",
            vec![
                reply(vec![call(
                    "read",
                    "read_node",
                    json!({"path":"src/lib.rs","location":""}),
                )]),
                fail(vec![
                    json!({"kind":"add_reference","role":"impl","file":"src/lib.rs","selector":"","rationale":"The whole file implements readiness."}),
                ]),
                success(),
            ],
            true,
            1,
        ),
        (
            "whole-file read",
            vec![
                reply(vec![call(
                    "read",
                    "read_node",
                    json!({"path":"src/lib.rs","location":""}),
                )]),
                fail(vec![add("page_id")]),
            ],
            false,
            0,
        ),
        (
            "implementation",
            vec![
                read("page"),
                fail(vec![
                    json!({"kind":"add_reference","role":"impl","file":"src/lib.rs","selector":"fn[page]","rationale":"Page returns the requested ID."}),
                ]),
                success(),
            ],
            true,
            1,
        ),
        ("anchor", vec![fail(vec![add("page_id")])], false, 0),
        (
            "selected excerpt",
            vec![
                reply(vec![call(
                    "search",
                    "search_text",
                    json!({"path":"src/lib.rs","pattern":"page_id","window_bytes":0}),
                )]),
                json!({"__finish_search":0,"use_first":true}),
                fail(vec![add("page_id")]),
                success(),
            ],
            true,
            1,
        ),
        (
            "confirm-selected-reference",
            vec![
                success(),
                read("page_id"),
                fail(vec![add("page_id")]),
                success(),
                success(),
            ],
            true,
            1,
        ),
        (
            "other assessor read",
            vec![read("page_id"), success(), fail(vec![add("page_id")])],
            false,
            0,
        ),
        ("unread", vec![fail(vec![add("page_id")])], false, 0),
        (
            "sibling read",
            vec![read("empty_page"), fail(vec![add("page_id")])],
            false,
            0,
        ),
        (
            "stdout",
            vec![
                read("page_id"),
                read("empty_page"),
                fail(vec![add("page_id"), add("empty_page"), manual.clone()]),
            ],
            false,
            0,
        ),
        (
            "negative-after-correction",
            vec![
                read("page_id"),
                fail(vec![add("page_id")]),
                fail(vec![manual.clone()]),
            ],
            false,
            1,
        ),
        (
            "new-regression",
            vec![fail(vec![
                json!({"kind":"manual","instruction":instruction,"rationale":"An unknown page ID is unchecked."}),
            ])],
            false,
            0,
        ),
    ] {
        let structural = matches!(case, "file root" | "implementation");
        let count = responses.len() + if structural { 2 } else { 0 };
        let evidence_path = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let observed = evidence_path.clone();
        let server = if structural {
            Server::structural(responses)
        } else {
            Server::start_with(responses, move || {
                let path = observed.lock().unwrap();
                let record = common::subject_record(path.as_ref().unwrap());
                assert_eq!(
                    record["determination"], false,
                    "no true result before the outstanding response is accepted"
                );
            })
        };
        let fixture = Fixture::new(&server.endpoint);
        *evidence_path.lock().unwrap() = Some(fixture.evidence.clone());
        common::coverage_setup(&fixture.project);
        let path = fixture.project.join("src/lib.rs");
        let source = "fn page_id() { assert_eq!(page(7), 7); }\nfn empty_page() { assert_eq!(page(0), 0); }\nfn another_page() { assert_eq!(page(9), 9); }\nfn page(id: usize) -> usize { id }\n";
        fs::write(&path, source).unwrap();
        if case == "anchor" {
            fs::write(fixture.project.join("md/requirements.md"),":::{req} ready\n:test: src/lib.rs#fn[page_id]\nThe test checks the page ID.\n:::\n").unwrap();
        }
        let stdout = case == "stdout";
        let output = if stdout {
            fixture.run(&["author", SUBJECT, "--stdout"])
        } else if matches!(
            case,
            "other assessor read" | "confirm-reassessment" | "confirm-selected-reference"
        ) {
            fixture.run(&["author", SUBJECT, "--policy", "confirm"])
        } else {
            fixture.run(&["author", SUBJECT])
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{case}: {stderr}");
        let record: Value = if stdout {
            assert_eq!(
                fs::read_to_string(&fixture.evidence).unwrap(),
                fixture.original
            );
            serde_json::from_slice(&output.stdout).unwrap()
        } else {
            serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap()
        };
        assert_eq!(record["determination"], expected, "{case}: {stderr}");
        let requests = server.finish();
        assert_eq!(requests.len(), count);
        if case == "reference-only" {
            for (index, request) in [&requests[2], &requests[4]].into_iter().enumerate() {
                let (system, message) = opening(&request.body);
                assert_eq!(
                    record["review_context"]["fresh"]["behavioral"],
                    "Previous judgment was false."
                );
                assert!(
                    system.contains(
                        "Assess only the requirement's observable behavioral obligations."
                    ),
                    "{system}"
                );
                for expected in [
                    "fn[page_id]",
                    "fn page_id()",
                    "assert_eq!(page(7), 7)",
                    "{test}`requirements.ready`",
                ] {
                    assert!(message.contains(expected), "{message}");
                }
                if index == 1 {
                    for expected in [
                        "fn[empty_page]",
                        "fn empty_page()",
                        "assert_eq!(page(0), 0)",
                    ] {
                        assert!(message.contains(expected), "{message}");
                    }
                }
            }
        }
        if case == "mixed" {
            let prompt = prompt_text(&requests[0].body);
            for guidance in [
                "Include both when both apply.",
                "For every correction, identify the obligation and explain why the observed evidence warrants the proposed change.",
                "For AddReference, explain how the item serves the proposed role.",
                "For Manual, give the instruction\nand explain what gap it closes.",
                "For AddReference, use a project-relative file and an outline selector identifying\nthe existing item; the empty selector names the file root.",
                "Cover every\nunacknowledged gap.",
                "A manual instruction does not acknowledge a gap.",
            ] {
                assert!(prompt.contains(guidance), "missing {guidance}");
            }
        }
        if markers > 0 {
            assert!(stderr.contains("(applied)"), "{stderr}");
        }
        if stdout {
            assert_eq!(
                record["corrections"],
                json!([add("page_id"), add("empty_page"), manual.clone()])
            );
            assert_eq!(record["requirement"], REQUIREMENT);
            assert!(
                record["inputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|input| input["requirements"] == SUBJECT)
            );
            assert!(
                stderr.contains(&format!(
                    "{SUBJECT}: proposed correction: Add `{{test}}` to `src/lib.rs#fn[empty_page]`"
                )),
                "{stderr}"
            );
            assert!(
                stderr.contains(&format!(
                    "{SUBJECT}: proposed correction: Add `{{test}}` to `src/lib.rs#fn[page_id]`"
                )),
                "{stderr}"
            );
            assert!(
                stderr.contains("proposed correction: Add `{test}`"),
                "{stderr}"
            );
            assert!(
                stderr.contains(&format!("{SUBJECT}: proposed correction: {instruction}")),
                "{stderr}"
            );
            assert!(!stderr.contains("(applied)"), "{stderr}");
        }
        if matches!(case, "mixed" | "new-regression") {
            assert!(
                stderr.contains(&format!("paused for manual work: {instruction}")),
                "{stderr}"
            );
        }
        assert!(
            !stderr.contains("The test asserts the expected page ID."),
            "{stderr}"
        );
        if matches!(case, "anchor" | "already present after reassessment") {
            assert!(stderr.lines().any(|line| line == format!("{SUBJECT}: paused; requested markers already present, no assessment inputs changed")), "{stderr}");
            assert_eq!(
                stderr.matches("Reassessing 1 subjects").count(),
                usize::from(case == "already present after reassessment"),
                "{stderr}"
            );
        }
        if case == "mixed" {
            assert!(
                stderr.contains("paused for manual work: Check the page boundary."),
                "{stderr}"
            );
            for name in ["page_id", "empty_page"] {
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains(&format!("src/lib.rs#fn[{name}]"))
                            && line.contains("(applied)")),
                    "{stderr}"
                );
            }
            let list = record["corrections"].as_array().unwrap();
            assert_eq!(
                list,
                &vec![
                    manual.clone(),
                    second_manual.clone(),
                    add("page_id"),
                    add("empty_page")
                ]
            );
            let rationale = record["rationale"].as_str().unwrap();
            assert!(rationale.contains("Add `{test}` to `src/lib.rs#fn[page_id]`"));
            assert!(rationale.contains(instruction));
            assert!(
                rationale
                    .find(list[0]["rationale"].as_str().unwrap())
                    .unwrap()
                    < rationale
                        .find(list[1]["rationale"].as_str().unwrap())
                        .unwrap()
            );
        }
        assert_eq!(
            stderr.contains(instruction),
            matches!(
                case,
                "mixed" | "new-regression" | "stdout" | "negative-after-correction"
            ),
            "{case}: {stderr}"
        );
        assert_eq!(
            stderr.contains("the assessor must inspect this exact item"),
            matches!(
                case,
                "unread" | "sibling read" | "whole-file read" | "other assessor read"
            )
        );
        if case == "inapplicable and valid" {
            assert!(
                stderr
                    .lines()
                    .any(|line| line.contains("../outside.rs#fn[check]")
                        && line.contains("expected a project-relative")),
                "{stderr}"
            );
            assert!(
                stderr
                    .lines()
                    .any(|line| line.contains("paused with unapplied correction")
                        && line.contains("src/lib.rs#fn[missing]")
                        && line.contains("no outline node matches")),
                "{stderr}"
            );
        }
        let role = if matches!(case, "implementation" | "file root") {
            "impl"
        } else {
            "test"
        };
        let marker = format!("// {{{role}}}`{SUBJECT}`\n");
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches(&marker).count(), markers, "{case}: {stderr}");
        let mut expected_source = source.to_owned();
        if case == "file root" {
            expected_source.push_str(&marker);
        }
        for target in match (role, markers) {
            ("impl", 1) if case == "file root" => &[][..],
            ("impl", 1) => &["fn page("][..],
            ("test", 1) => &["fn page_id("],
            ("test", 2) => &["fn page_id(", "fn empty_page("],
            ("test", 3) => &["fn page_id(", "fn empty_page(", "fn another_page("],
            (_, 0) => &[],
            _ => unreachable!(),
        } {
            expected_source = expected_source.replacen(target, &format!("{marker}{target}"), 1);
        }
        assert_eq!(text, expected_source, "{case}");
        assert!(record.get("correction_findings").is_none());
        if !expected {
            assert!(!record["corrections"].as_array().unwrap().is_empty());
        }
    }
}

// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.corrections.apply.deduplication`
// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.reassessment.unchanged`
// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.reassessment`
// {test}`requirements.authoring.corrections.apply`
// {test}`requirements.authoring.submission`
#[test]
// {test}`requirements.authoring.persistence.fingerprints`
fn stale_and_already_present_references_do_not_retry_unchanged_inputs() {
    for case in ["present", "changed", "ignored"] {
        let stale = case == "changed";
        let ignored = case == "ignored";
        let project_path = std::sync::Arc::new(std::sync::OnceLock::<PathBuf>::new());
        let file = project_path.clone();
        let mut turn = 0;
        let server = Server::start_with(
            vec![
                reply(vec![call(
                    "read",
                    "read_node",
                    json!({"path":"src/lib.rs","location":"fn[check]"}),
                )]),
                reply(vec![call(
                    "submit",
                    "submit_result",
                    json!({"result":{"status":"failed","corrections":[{"kind":"add_reference","rationale":"The test asserts the expected page ID.","role":"test","file":"src/lib.rs","selector":"fn[check]"}]}}),
                )]),
            ],
            move || {
                turn += 1;
                if ignored && turn == 2 {
                    let root = file.get().unwrap().parent().unwrap().parent().unwrap();
                    fs::write(root.join(".gitignore"), "src/lib.rs\n").unwrap();
                }
                if stale && turn == 2 {
                    fs::write(file.get().unwrap(), "fn check() { changed(); }\n").unwrap();
                }
            },
        );
        let fixture = Fixture::new(&server.endpoint);
        let path = fixture.project.join("src/lib.rs");
        project_path.set(path.clone()).unwrap();
        let source = if stale || ignored {
            "fn check() { original(); }\n".into()
        } else {
            format!("// {{test}}`{SUBJECT}`\nfn check() {{ original(); }}\n")
        };
        fs::write(&path, &source).unwrap();
        let observed = habeas::outline_input(&fixture.project, "src/lib.rs", "fn[check]").unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(server.finish().len(), 2);
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            if stale {
                "fn check() { changed(); }\n"
            } else {
                &source
            }
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("item changed since assessment"),
            stale
        );
        if ignored {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("outside reference discovery"),
                "{output:?}"
            );
        }
        let record: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(record["determination"], false);
        assert!(record["inputs"].as_array().unwrap().contains(&observed));
        if stale {
            assert_ne!(
                observed,
                habeas::outline_input(&fixture.project, "src/lib.rs", "fn[check]").unwrap()
            );
        }
    }
}

// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.corrections.apply.deduplication`
// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.corrections.apply`
#[test]
fn only_delivered_item_contents_or_retained_search_excerpts_qualify_reference_edits() {
    let target = "fn[check]";
    let file = "src/checks.rs";
    let source = "fn check() { assert_eq!(ready_count(), 17); }\n";
    let search = || {
        reply(vec![call(
            "search",
            "search_text",
            json!({"path":file,"pattern":"ready_count","window_bytes":0}),
        )])
    };
    for (kind, mut steps, qualifies) in [
        ("mandatory", vec![], true),
        (
            "read",
            vec![reply(vec![call(
                "read",
                "read_node",
                json!({"path":file,"location":target}),
            )])],
            true,
        ),
        (
            "list",
            vec![reply(vec![call("list", "list_sources", json!({}))])],
            false,
        ),
        (
            "outline",
            vec![reply(vec![call(
                "outline",
                "outline_source",
                json!({"path":file}),
            )])],
            false,
        ),
        (
            "edge",
            vec![reply(vec![call(
                "edges",
                "outgoing_edges",
                json!({"data":{"Requirement":"requirements.other"},"label":"Implements"}),
            )])],
            false,
        ),
        (
            "discarded hit",
            vec![search(), json!({"__finish_search":0})],
            false,
        ),
        (
            "retained hit",
            vec![search(), json!({"__finish_search":0,"use_first":true})],
            true,
        ),
    ] {
        let finding = json!({"kind":"add_reference","role":"impl","file":file,"selector":target,"rationale":"Check enforces the ready count."});
        steps.push(reply(vec![call(
            "submit",
            "submit_result",
            json!({"result":{"status":"failed","corrections":[finding]}}),
        )]));
        let adds_marker = qualifies && kind != "mandatory";
        if adds_marker {
            steps.push(reply(vec![call("done", "submit_result", json!({"result":{"status":"success","rationale":"The selected item is now linked."}}))]));
        }
        let count = steps.len() + if adds_marker { 2 } else { 1 };
        let server = Server::structural(steps);
        let fixture = Fixture::new(&server.endpoint);
        let path = fixture.project.join(file);
        fs::write(&path, source).unwrap();
        let anchor = if kind == "mandatory" {
            format!(":impl: {file}#{target}\n")
        } else {
            String::new()
        };
        fs::write(fixture.project.join("md/requirements.md"), format!(":::{{req}} ready\n{anchor}Readiness.\n:::\n\n:::{{req}} other\n:impl: {file}#{target}\nA separate requirement.\n:::\n")).unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{kind}: {stderr}");
        let requests = server.finish();
        assert_eq!(requests.len(), count);
        let expected = if adds_marker {
            format!("// {{impl}}`{SUBJECT}`\n{source}")
        } else {
            source.to_owned()
        };
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            expected,
            "{kind}: {stderr}"
        );
        assert_eq!(
            stderr.contains("the assessor must inspect this exact item"),
            !qualifies,
            "{kind}: {stderr}"
        );
        let record: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(record["determination"], adds_marker, "{kind}");
        if !qualifies {
            assert_eq!(record["corrections"], json!([finding]));
            assert!(
                !record["inputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|i| i["file"] == file && i["item"] == target)
            );
        }
        if kind == "mandatory" {
            assert!(prompt_text(&requests[0].body).contains("assert_eq!(ready_count(), 17)"));
        } else {
            let response: Value = serde_json::from_str(
                requests[1].body["messages"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()["content"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            assert!(response.get("error").is_none(), "{kind}: {response}");
            match kind {
                "list" => assert!(response.to_string().contains(file), "{response}"),
                "outline" => assert!(response.to_string().contains(target), "{response}"),
                "edge" => assert_eq!(response["targets"].as_array().unwrap().len(), 1),
                "discarded hit" | "retained hit" => assert!(
                    response["matches"][0]["excerpt"]
                        .as_str()
                        .unwrap()
                        .contains("ready_count")
                ),
                _ => (),
            }
        }
    }
}

// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.corrections.apply.deduplication`
// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.corrections.apply.preservation`
// {test}`requirements.authoring.corrections.apply.selection`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.corrections.apply`
#[test]
fn one_round_inserts_markers_at_multiple_items_and_the_root_of_the_same_file() {
    let targets = [("fn[second]", "test"), ("", "impl"), ("fn[first]", "test")];
    let reads = targets.map(|(selector, _)| {
        call(
            &format!("read-{selector}"),
            "read_node",
            json!({"path":"src/lib.rs","location":selector}),
        )
    });
    let additions = targets.map(|(selector, role)| json!({"kind":"add_reference","role":role,"file":"src/lib.rs","selector":selector,"rationale":"The selected item supports readiness."}));
    let failed = |items: Vec<Value>| {
        reply(vec![call(
            "add",
            "submit_result",
            json!({"result":{"status":"failed","corrections":items}}),
        )])
    };
    let server = Server::script(
        vec![
            reply(vec![reads[1].clone()]),
            failed(vec![additions[1].clone()]),
            reply(vec![reads[0].clone(), reads[2].clone()]),
            failed(vec![additions[0].clone(), additions[2].clone()]),
            successful_review(),
            successful_review(),
        ],
        true,
        || {},
    );
    let fixture = Fixture::new(&server.endpoint);
    let file = fixture.project.join("src/lib.rs");
    let first = "fn first() { assert!(ready()); }\n";
    let middle = "\nconst SENTINEL: usize = 19;\n\n";
    let second = "fn second() { assert_eq!(ready_count(), SENTINEL); }\n";
    fs::write(&file, format!("{first}{middle}{second}")).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let marker = format!("// {{test}}`{SUBJECT}`\n");
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        format!("{marker}{first}{middle}{marker}{second}// {{impl}}`{SUBJECT}`\n")
    );
    assert_eq!(stderr.matches("(applied)").count(), 3, "{stderr}");
    for (selector, role) in targets {
        let target = if selector.is_empty() {
            "src/lib.rs".to_owned()
        } else {
            format!("src/lib.rs#{selector}")
        };
        assert!(
            stderr.lines().any(|line| line.contains(&target)
                && line.contains(&format!("{{{role}}}"))
                && line.contains("(applied)")),
            "{stderr}"
        );
    }
    assert_eq!(server.finish().len(), 6);
}

// {test}`requirements.authoring.corrections.apply.deduplication`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.corrections.apply`
#[test]
fn reference_deduplication_distinguishes_roles_and_definitions_for_the_same_item() {
    let test = format!("// {{test}}`{SUBJECT}`\n");
    let implementation = format!("// {{impl}}`{SUBJECT}`\n");
    let other = format!("// {{test}}`{}`\n", "requirements.other");
    let function = "fn check() { assert!(ready()); }\n";
    let add = |role| json!({"kind":"add_reference","role":role,"file":"src/lib.rs","selector":"fn[check]","rationale":"Check verifies the readiness invariant."});
    for existing in ["", test.as_str(), other.as_str()] {
        let read = || {
            reply(vec![call(
                "read",
                "read_node",
                json!({"path":"src/lib.rs","location":"fn[check]"}),
            )])
        };
        let fail = |items: Vec<Value>| {
            reply(vec![call(
                "add",
                "submit_result",
                json!({"result":{"status":"failed","corrections":items}}),
            )])
        };
        let server = Server::script(
            vec![
                read(),
                fail(vec![add("impl")]),
                read(),
                fail(vec![add("test"), add("test")]),
                successful_review(),
                successful_review(),
            ],
            true,
            || {},
        );
        let fixture = Fixture::new(&server.endpoint);
        let requirements = fixture.project.join("md/requirements.md");
        let mut book = fs::read_to_string(&requirements).unwrap();
        book.push_str("\n:::{req} other\nA separate requirement.\n:::\n");
        fs::write(requirements, book).unwrap();
        let file = fixture.project.join("src/lib.rs");
        fs::write(&file, format!("{existing}{function}")).unwrap();
        let result = fixture.run(&["author", SUBJECT]);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{existing}: {stderr}");
        let edited = fs::read_to_string(&file).unwrap();
        let comments = edited.strip_suffix(function).unwrap();
        let mut expected = vec![implementation.trim_end(), test.trim_end()];
        if existing == other {
            expected.push(other.trim_end());
        }
        expected.sort_unstable();
        let mut written: Vec<_> = comments.lines().collect();
        written.sort_unstable();
        assert_eq!(written, expected, "{existing}: {stderr}");
        assert_eq!(
            stderr.matches("(already present)").count(),
            usize::from(existing == test)
        );
        if existing == test {
            assert!(
                stderr.contains(&format!(
                    "{SUBJECT}: Add `{{test}}` to `src/lib.rs#fn[check]` (already present)"
                )),
                "{stderr}"
            );
        }
        assert_eq!(
            stderr.matches("(applied)").count(),
            if existing == test { 1 } else { 2 }
        );
        assert_eq!(server.finish().len(), 6);
    }
}

// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.reassessment.paused`
// {test}`requirements.authoring.corrections.apply.deduplication`
// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.reassessment.iteration`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.corrections.apply`
// {test}`requirements.authoring.reporting`
#[test]
// {test}`requirements.authoring.corrections`
fn read_only_correction_pauses_the_subject_after_applying_writable_siblings() {
    let files = ["src/locked.rs", "src/writable.rs"];
    let read = |file| {
        call(
            file,
            "read_node",
            json!({"path":file,"location":"fn[check]"}),
        )
    };
    let add = |file| json!({"kind":"add_reference","role":"test","file":file,"selector":"fn[check]","rationale":"The assertion checks readiness."});
    let corrections = files.map(add);
    let server = Server::start(vec![
        reply(files.map(read).to_vec()),
        reply(vec![call(
            "add",
            "submit_result",
            json!({"result":{"status":"failed","corrections":corrections}}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let [locked, writable] = files.map(|name| fixture.project.join(name));
    let source = "fn check() { assert!(ready()); }\nfn unrelated() {}\n";
    fs::write(&locked, source).unwrap();
    fs::write(&writable, source).unwrap();
    let original_permissions = fs::metadata(&locked).unwrap().permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&locked, readonly).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    fs::set_permissions(&locked, original_permissions).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|s| s.contains("paused with unapplied correction")
                && s.contains("src/locked.rs#fn[check]")
                && s.contains("read-only")),
        "{stderr}"
    );
    assert!(
        stderr
            .lines()
            .any(|s| s.contains("src/writable.rs#fn[check]") && s.contains("(applied)")),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(locked).unwrap(), source);
    assert_eq!(
        fs::read_to_string(writable).unwrap(),
        format!("// {{test}}`{SUBJECT}`\n{source}")
    );
    let saved: Value = serde_json::from_slice(&fs::read(fixture.evidence).unwrap()).unwrap();
    assert_eq!(saved["determination"], false);
    assert_eq!(saved["corrections"], json!(corrections));
    assert_eq!(server.finish().len(), 2);
}

// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.corrections.apply.preservation`
// {test}`requirements.authoring.corrections.apply`
#[test]
fn applying_a_reference_preserves_intervening_edits_to_other_items_in_the_file() {
    let check = "fn check() { assert_eq!(actual(), expected()); }\n";
    let initial = format!("{check}fn other() {{ original(); }}\n");
    let revised = format!("fn other() {{ revised(); }}\n{check}");
    let updated = revised.clone();
    let file = std::sync::Arc::new(std::sync::OnceLock::<PathBuf>::new());
    let edit = file.clone();
    let mut turn = 0;
    let server = Server::start_with(
        vec![
            reply(vec![call(
                "read",
                "read_node",
                json!({"path":"src/lib.rs","location":"fn[check]"}),
            )]),
            reply(vec![call(
                "add",
                "submit_result",
                json!({"result":{"status":"failed","corrections":[{"kind":"add_reference","role":"test","file":"src/lib.rs","selector":"fn[check]","rationale":"Check compares actual and expected results."}]}}),
            )]),
            reply(vec![call(
                "done",
                "submit_result",
                json!({"result":{"status":"success","rationale":"The test is now linked."}}),
            )]),
        ],
        move || {
            turn += 1;
            if turn == 2 {
                fs::write(edit.get().unwrap(), &updated).unwrap();
            }
        },
    );
    let fixture = Fixture::new(&server.endpoint);
    let path = fixture.project.join("src/lib.rs");
    fs::write(&path, initial).unwrap();
    file.set(path.clone()).unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.finish().len(), 3);
    let expected = revised.replace(check, &format!("// {{test}}`{SUBJECT}`\n{check}"));
    assert_eq!(fs::read_to_string(path).unwrap(), expected);
}

// {test}`requirements.authoring.refresh`
// {test}`requirements.authoring.persistence.fingerprints`
#[test]
fn an_applied_reference_keeps_the_original_read_and_reassessment_records_the_edit() {
    let record_path = std::sync::Arc::new(std::sync::OnceLock::<PathBuf>::new());
    let saved_path = record_path.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut turn = 0;
    let read = |selector: &str| {
        reply(vec![call(
            "read",
            "read_node",
            json!({"path":"src/lib.rs","location":selector}),
        )])
    };
    let correction = json!({"kind":"add_reference", "role":"test", "file":"src/lib.rs", "selector":"fn[check]", "rationale":"Check tests readiness."});
    let server = Server::start_with(
        vec![
            read(""),
            read("fn[check]"),
            reply(vec![call(
                "failed",
                "submit_result",
                json!({"result":{"status":"failed","corrections":[correction]}}),
            )]),
            read(""),
            reply(vec![call(
                "done",
                "submit_result",
                json!({"result":{"status":"success","rationale":"Covered."}}),
            )]),
        ],
        move || {
            turn += 1;
            if turn == 4 {
                let bytes = fs::read(saved_path.get().unwrap()).unwrap();
                sender
                    .send(serde_json::from_slice::<Value>(&bytes).unwrap())
                    .unwrap();
            }
        },
    );
    let fixture = Fixture::new(&server.endpoint);
    record_path.set(fixture.evidence.clone()).unwrap();
    fs::write(fixture.project.join("src/lib.rs"), "fn check() {}\n").unwrap();
    let before_refs = habeas::reference_set_digest_for(&fixture.project, SUBJECT).unwrap();
    let before = habeas::outline_input(&fixture.project, "src/lib.rs", "").unwrap();
    let output = fixture.run(&["author", SUBJECT]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.finish().len(), 5);
    let after = habeas::outline_input(&fixture.project, "src/lib.rs", "").unwrap();
    let after_refs = habeas::reference_set_digest_for(&fixture.project, SUBJECT).unwrap();
    assert_ne!(before_refs, after_refs);
    let failed = receiver.try_recv().unwrap();
    let success: Value = serde_json::from_slice(&fs::read(fixture.evidence).unwrap()).unwrap();
    for (record, verdict, observed, refs) in [
        (&failed, false, &before, &before_refs),
        (&success, true, &after, &after_refs),
    ] {
        assert_eq!(record["determination"], verdict);
        let inputs = record["inputs"].as_array().unwrap();
        assert!(inputs.contains(observed));
        assert_eq!(record["references"].as_str(), Some(refs.as_str()));
    }
}

// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.corrections.rationale`
#[test]
// {test}`requirements.authoring.submission`
fn malformed_definition_corrections_can_be_repaired_before_writing_evidence() {
    for corrections in [
        json!([]),
        json!([{"kind":"manual","instruction":"","rationale":"The boundary is untested."}]),
        json!([{"kind":"manual","instruction":" \t","rationale":"The boundary is untested."}]),
        json!([{"kind":"manual","instruction":"Add an assertion.","rationale":" "}]),
        json!([{"kind":"manual","instruction":"Add a test."}]),
        json!([{"kind":"add_reference","role":"test","file":"src/lib.rs","selector":"fn[ready_test]"}]),
        json!([{"kind":"add_reference","role":"test","file":"src/lib.rs","selector":"fn[ready_test]","rationale":""}]),
        json!([{"kind":"add_reference","role":"impl","file":"src/lib.rs","selector":"fn[ready]","rationale":" \t"}]),
        json!([{"kind":"other","instruction":"Add a test.","rationale":"Tests are missing."}]),
        json!([{"kind":"manual","instruction":"Add a test.","rationale":"Missing test.","role":"test"}]),
        json!([{"kind":"add_reference","role":"impl","file":"src/lib.rs","rationale":"Linked code implements this."}]),
        json!([{"kind":"add_reference","role":"cite","file":"src/lib.rs","selector":"fn[ready]","rationale":"This function cites the requirement."}]),
        json!([{"kind":"add_reference","file":"src/lib.rs","selector":"fn[ready]","rationale":"This function implements readiness."}]),
        json!([{"kind":"add_reference","role":"impl","selector":"fn[ready]","rationale":"This function implements readiness."}]),
        json!([{"kind":"add_reference","role":"impl","file":" ","selector":"fn[ready]","rationale":"This function implements readiness."}]),
        json!([{"kind":"manual","rationale":"Coverage is missing."}]),
    ] {
        let server = Server::start(vec![
            reply(vec![
                call(
                    "read-impl",
                    "read_node",
                    json!({"path":"src/lib.rs","location":"fn[ready]"}),
                ),
                call(
                    "read-test",
                    "read_node",
                    json!({"path":"src/lib.rs","location":"fn[ready_test]"}),
                ),
            ]),
            reply(vec![call(
                "invalid",
                "submit_result",
                json!({"result":{"status":"failed","corrections":corrections}}),
            )]),
            successful_review(),
        ]);
        let fixture = Fixture::new(&server.endpoint);
        let source_before = fs::read(fixture.project.join("src/lib.rs")).unwrap();
        assert!(
            fixture.run(&["author", SUBJECT]).status.success(),
            "{corrections}"
        );
        assert_eq!(fixture.usage()["outcome"], "completed");
        let requests = server.finish();
        assert_eq!(requests.len(), 3);
        let messages = requests[2].body["messages"].as_array().unwrap();
        assert_eq!(messages.last().unwrap()["role"], "tool");
        let record: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(record["determination"], true);
        assert_eq!(
            fs::read(fixture.project.join("src/lib.rs")).unwrap(),
            source_before
        );
        let feedback = messages.last().unwrap()["content"].as_str().unwrap();
        assert!(!feedback.contains("accepted"), "{feedback}");
        if corrections[0]["kind"] == "add_reference"
            && corrections[0]["rationale"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
        {
            assert!(feedback.contains("rationale"), "{feedback}");
        }
        assert!(
            feedback.contains("error")
                || feedback.contains("nonempty")
                || feedback.contains("missing")
                || feedback.contains("unknown")
                || feedback.contains("invalid"),
            "{feedback}"
        );
    }
}

// {test}`requirements.authoring.reassessment.paused`
// {test}`requirements.authoring.corrections.apply.observed_item`
// {test}`requirements.authoring.reporting.corrections`
// {test}`requirements.authoring.reporting`
// {test}`requirements.authoring.corrections`
// {test}`requirements.authoring.corrections.apply`
#[test]
fn unreachable_reference_targets_are_reported_without_writing_or_retrying() {
    for (file, selector, reason) in [
        ("/outside.rs", "", "expected a project-relative source path"),
        (
            "../outside.rs",
            "",
            "expected a project-relative source path",
        ),
        (
            "src/lib.rs",
            "fn[",
            "invalid outline selector \"fn[\": unclosed `[`",
        ),
        ("src/lib.rs", "fn[missing]", "no outline node matches"),
        ("src/lib.rs", "fn[ambiguous]", "is ambiguous"),
    ] {
        let correction = json!({"kind":"add_reference","role":"impl","file":file,"selector":selector,"rationale":"The selected item implements readiness."});
        let server = Server::structural(vec![reply(vec![call(
            "invalid-target",
            "submit_result",
            json!({"result":{"status":"failed","corrections":[correction]}}),
        )])]);
        let fixture = Fixture::new(&server.endpoint);
        if selector == "fn[ambiguous]" {
            fs::write(
                fixture.project.join("src/lib.rs"),
                "fn ambiguous() { first(); }\nfn ambiguous() { second(); }\n",
            )
            .unwrap();
        }
        let before = fs::read(fixture.project.join("src/lib.rs")).unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let message = stderr
            .lines()
            .find(|line| line.contains("paused with unapplied correction"))
            .unwrap();
        assert!(
            message.contains(SUBJECT)
                && message.contains(&format!("Add `{{impl}}` to `{file}#{selector}`"))
                && message.contains(reason),
            "{message}"
        );
        assert_eq!(server.finish().len(), 2);
        assert_eq!(
            fs::read(fixture.project.join("src/lib.rs")).unwrap(),
            before
        );
        let saved: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
        assert_eq!(saved["determination"], false);
        assert_eq!(saved["corrections"], json!([correction]));
    }
}

// {test}`requirements.sdk.habeas.github_nodes.related`
#[test]
fn author_persists_a_manual_correction_and_the_tracking_inputs_for_an_unrelated_issue() {
    let issue = "example/app#125";
    let related = "example/app#126";
    let reason = "This issue concerns deployment rather than the acknowledged test gap.";
    let server = Server::start(vec![
        reply(vec![call(
            "assessment",
            "submit_result",
            json!({"result":{"status":"acknowledged_gap","entries":[issue,related],"rationale":"One acknowledged gap."}}),
        )]),
        reply(vec![call(
            "relevance",
            "submit_result",
            json!({"result":[{"issue":issue,"related":false,"rationale":reason},{"issue":related,"related":true,"rationale":"Tracks the test gap"}]}),
        )]),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let source = fixture.project.join("src/lib.rs");
    let original = fs::read_to_string(&source).unwrap();
    fs::write(
        source,
        original.replace(
            "// :github: example/app#125",
            "// :github: example/app#125\n// :github: example/app#126",
        ),
    )
    .unwrap();
    let cache = if cfg!(windows) {
        "habeas/state/github"
    } else {
        "habeas/github"
    };
    let cache = fixture.state.join(cache);
    fs::create_dir_all(&cache).unwrap();
    let fetched = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (number, reference, title, body) in [
        (
            125,
            issue,
            "Deployment scheduling",
            "Move deployments after noon.",
        ),
        (
            126,
            related,
            "Missing ready assertion",
            "Test the acknowledged gap.",
        ),
    ] {
        let entry = json!({"issue":reference,"api":"http://127.0.0.1:9","fetched":fetched,"state":"open","title":title,"body":body});
        fs::write(
            cache.join(format!("example+app+{number}.json")),
            entry.to_string(),
        )
        .unwrap();
    }
    let output = fixture.run(&["author", SUBJECT, "-v"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(reason),
        "{output:?}"
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    let supplied = prompt_text(&requests[1].body);
    for text in [
        "One acknowledged gap.",
        "Deployment scheduling",
        "Move deployments after noon.",
    ] {
        assert!(supplied.contains(text), "{supplied}");
    }
    let record: Value = serde_json::from_slice(&fs::read(&fixture.evidence).unwrap()).unwrap();
    assert_eq!(record["determination"], false);
    assert_eq!(record["corrections"].as_array().unwrap().len(), 1);
    let correction = &record["corrections"][0];
    assert_eq!(correction["kind"], "manual");
    assert!(correction["instruction"].as_str().unwrap().contains(issue));
    assert!(
        !correction["instruction"]
            .as_str()
            .unwrap()
            .contains(related)
    );
    assert_eq!(correction["rationale"], reason);
    let dependencies = record["dependencies"].as_array().unwrap();
    let fixme = dependencies
        .iter()
        .find_map(|d| d["Node"][0].get("Fixme"))
        .expect("persisted acknowledgment read");
    assert_eq!(fixme["subject"], SUBJECT);
    assert_eq!(fixme["file"], "src/lib.rs");
    for reference in [issue, related] {
        assert!(
            dependencies
                .iter()
                .any(|d| d["Node"][0]["GithubIssue"] == reference)
        );
    }
    assert!(
        dependencies
            .iter()
            .any(|d| d["OutgoingEdges"][0]["Fixme"] == *fixme
                && d["OutgoingEdges"][1] == "TrackingIssue")
    );
}

// {test}`requirements.authoring.refresh.force`
// {test}`requirements.authoring.stale_reassessment.retention`
// {test}`requirements.authoring.stale_reassessment.changed_premise`
// {test}`requirements.authoring.persistence.precedent`
// {test}`requirements.authoring.stale_inputs.roles`
// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.authoring.assessment_kind.stale`
// {test}`requirements.authoring.assessment_kind.fresh`
// {test}`requirements.authoring.assessment_kind.current_criterion`
// {test}`requirements.authoring.assessment_kind.independent_attempts`
// {test}`requirements.authoring.stale_assertion`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.stale_inputs`
// {test}`requirements.authoring.corrections.coverage`
#[test]
// {test}`requirements.authoring.stale_inputs.unknown`
fn author_routes_changed_test_by_its_previous_criterion_judgment() {
    let rationale = "The test compares the returned page ID to the requested ID.";
    let renewed_reason = "Adding log() leaves the page-ID equality assertion unchanged, so the original reasoning still holds.";
    let invalidation =
        "The paging test now checks only presence. Returning the wrong ID satisfies it.";
    let verdict = |accepted, why| {
        reply(vec![call(
            "verdict",
            "submit_result",
            json!({"result":definition_result(json!(accepted),why)}),
        )])
    };
    let server = Server::start(vec![
        verdict(true, rationale),
        verdict(true, renewed_reason),
        verdict(true, renewed_reason),
        reply(vec![call(
            "add_marker",
            "submit_result",
            json!({"result":{"status":"failed","corrections":[{
                "kind":"add_reference","role":"test","file":"src/lib.rs",
                "selector":"fn[paging]","rationale":"Mark the paging test."
            }]}}),
        )]),
        verdict(false, invalidation),
        verdict(true, rationale),
        verdict(true, rationale),
        verdict(true, rationale),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let source = fixture.project.join("src/lib.rs");
    fs::write(
        fixture.project.join("md/requirements.md"),
        ":::{req} ready\nReturn the requested page ID.\n:::\n",
    )
    .unwrap();
    let read_record = || common::subject_record(&fixture.evidence);
    let run = |statements, options: &[&str]| {
        fs::write(
            &source,
            format!("// {{test}}`requirements.ready`\nfn paging() {{ {statements} }}\n"),
        )
        .unwrap();
        let mut args = vec!["author", SUBJECT];
        args.extend_from_slice(options);
        let output = fixture.run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        read_record()
    };
    fs::remove_file(&fixture.evidence).unwrap();
    let first = run("assert_eq!(page.id(), requested);", &[]);
    assert_eq!(
        first["review_context"]["fresh"]["behavioral"],
        "Missing evidence."
    );
    let retained = run(
        "log(); assert_eq!(page.id(), requested);",
        &["--policy", "confirm"],
    );
    assert_eq!(
        retained["criteria"]["structural"],
        first["criteria"]["structural"]
    );
    assert_eq!(retained["review_context"]["reused"], json!(["structural"]));
    assert_eq!(
        retained["review_context"]["decisions"]["behavioral"]["decision"],
        "retained"
    );
    assert_eq!(retained["determination"], true);
    let retained_input =
        habeas::outline_input(&fixture.project, "src/lib.rs", "fn[paging]").unwrap();
    assert!(
        retained["inputs"]
            .as_array()
            .unwrap()
            .contains(&retained_input)
    );
    assert_eq!(
        retained["review_context"]["decisions"]["behavioral"]["rationale"],
        renewed_reason
    );
    assert!(
        retained["rationale"]
            .as_str()
            .unwrap()
            .contains(renewed_reason)
    );
    assert_eq!(
        retained["review_context"]["decisions"]["behavioral"]["previous_judgment"],
        true
    );
    fs::write(&fixture.evidence, serde_json::to_vec(&first).unwrap()).unwrap();
    let rejected = run("assert!(page.is_some());", &[]);
    assert!(
        rejected["review_context"]["decisions"]["behavioral"]["rationale"]
            .as_str()
            .unwrap()
            .contains(invalidation)
    );
    assert_eq!(rejected["determination"], false);
    assert_eq!(
        rejected["criteria"]["behavioral"]["output"],
        definition_result(json!(false), invalidation)
    );
    let rejected_input =
        habeas::outline_input(&fixture.project, "src/lib.rs", "fn[paging]").unwrap();
    assert!(
        rejected["inputs"]
            .as_array()
            .unwrap()
            .contains(&rejected_input)
    );
    assert_eq!(
        rejected["review_context"]["decisions"]["behavioral"]["previous_judgment"],
        true
    );
    assert_eq!(
        rejected["review_context"]["decisions"]["behavioral"]["decision"],
        "overturned"
    );
    let fresh = run("assert_eq!(page.id(), requested);", &[]);
    assert_eq!(
        fresh["review_context"]["fresh"]["behavioral"],
        "Previous judgment was false."
    );
    let mut older = run("assert_eq!(page.id(), requested);", &["--force"]);
    older["criteria"]["behavioral"]["revision"] = json!("previous-review-version");
    fs::write(&fixture.evidence, serde_json::to_vec(&older).unwrap()).unwrap();
    let upgraded = run("log(); assert_eq!(page.id(), requested);", &[]);
    assert_eq!(
        upgraded["review_context"]["fresh"]["behavioral"],
        "The review version changed."
    );
    let requests = server.finish();
    assert_eq!(opening(&requests[1].body), opening(&requests[2].body));
    for request in &requests[1..4] {
        assert_eq!(
            request.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["role"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["system", "user"]
        );
    }
    for request in &requests[1..5] {
        let prior = rationale;
        let (system, subject) = opening(&request.body);
        assert!(system.contains("Trust the previous judgment"));
        assert!(!system.contains("Testing criteria:"));
        assert!(
            system
                .contains("For a previous FIXME judgment: Revisit the recorded acknowledged gaps")
        );
        assert!(system.contains("For each Manual correction, identify the obligation, explain why the observed evidence warrants the instruction, and explain the gap the instruction would close."));
        assert!(system.contains("Preserve the substantive grounds that still support the decision, explain which changes mattered, and identify premises you could not check."));
        assert!(system.contains("explicitly identifying any premise too vague to check"));
        assert!(system.contains("For attached roots check assumptions and assertions."));
        assert!(system.contains("To reverse, identify the old premise, concrete current evidence or changed obligation, and why it defeats the justification."));
        for expected in [prior, "primary input contents", "fn[paging]"] {
            assert!(subject.contains(expected), "{subject}");
        }
    }
    assert!(
        requests[4]
            .body
            .to_string()
            .contains("only manual corrections")
    );
    for request in &requests[1..3] {
        let (_, retained_subject) = opening(&request.body);
        assert!(retained_subject.contains("log(); assert_eq!(page.id(), requested);"));
    }
    let (_, rejected_subject) = opening(&requests[4].body);
    assert!(rejected_subject.contains("assert!(page.is_some());"));
    for request in std::iter::once(&requests[0]).chain(&requests[5..]) {
        let (system, subject) = opening(&request.body);
        assert!(system.contains(
            "Form an independent judgment from the underlying declarations, source, and"
        ));
        assert!(subject.contains("Return the requested page ID."));
        assert!(subject.contains("assert_eq!(page.id(), requested);"));
        assert!(system.contains("Testing criteria:"));
        assert!(!subject.contains(rationale) && !subject.contains(invalidation));
    }
}

// {test}`requirements.authoring.persistence.precedent`
// {test}`requirements.authoring.submission`
// {test}`requirements.authoring.stale_reassessment.changed_premise`
// {test}`requirements.authoring.stale_inputs.roles`
// {test}`requirements.authoring.stale_inputs.secondary_only`
// {test}`requirements.authoring.stale_reassessment.observed_sources`
// {test}`requirements.authoring.stale_reassessment.retention`
// {test}`requirements.authoring.stale_reassessment.scope`
// {test}`requirements.authoring.persistence`
// {test}`requirements.authoring.prompt_parts`
// {test}`requirements.authoring.stale_inputs`
// {test}`requirements.authoring.stale_reassessment`
// {test}`requirements.ci.authoring_inputs`
// {test}`requirements.authoring.assessment_kind.stale`
#[test]
fn example_reassessment_distinguishes_context_roots_and_changed_obligations() {
    for anchor in [false, true] {
        const EXAMPLE: &str = "requirements.ready_case";
        let read_helper = || {
            reply(vec![call(
                "helper",
                "read_node",
                json!({"path":"src/lib.rs","location":"fn[helper]"}),
            )])
        };
        let context_reason = "The helper now logs but retains the ready() == 1 assertion; the prior reasoning remains valid.";
        let attachment_reason = "The added root also asserts ready() == 1, agreeing with both the criterion and the helper assertion on which the prior judgment relied.";
        let changed_reason = "The current criterion says Ready returns two, but the retained assertion expects one; that premise no longer supports the criterion.";
        let verdict = |accepted, reason| {
            reply(vec![call(
                "verdict",
                "submit_result",
                json!({"result":definition_result(json!(accepted), reason)}),
            )])
        };
        let server = Server::start(vec![
            read_helper(),
            verdict(
                true,
                "The helper's ready() == 1 assertion establishes that Ready returns one.",
            ),
            read_helper(),
            verdict(true, context_reason),
            verdict(true, attachment_reason),
            verdict(false, changed_reason),
        ]);
        let fixture = Fixture::new(&server.endpoint);
        let book = fixture.project.join("md/requirements.md");
        let source = fixture.project.join("src/lib.rs");
        let declaration = format!(
            ":::{{req}} ready\nReady.\n:::\n\n:::{{example}} ready_case\nReady returns one. {{cite}}`requirements.ready`\n:::\n"
        );
        let original = format!(
            "// {{test}}`{EXAMPLE}`\nfn test_ready() {{ helper(); }}\nfn helper() {{ assert_eq!(ready(), 1); }}\nfn another() {{ assert_eq!(ready(), 1); }}\n"
        );
        let run = || {
            let output = fixture.run(&["author", EXAMPLE]);
            assert!(output.status.success(), "{output:?}");
        };
        fs::write(&book, &declaration).unwrap();
        fs::write(&source, &original).unwrap();
        run();
        let context_change =
            original.replace("helper() { assert_eq!", "helper() { log(); assert_eq!");
        fs::write(&source, &context_change).unwrap();
        run();
        let renewed = common::subject_record(
            &fixture
                .project
                .join("evidence/requirements.ready_case.json"),
        );
        assert!(renewed["inputs"].to_string().contains("fn[helper]"));
        assert!(renewed["dependencies"].to_string().contains("fn[helper]"));
        assert_eq!(renewed["determination"], true);
        assert!(
            renewed["rationale"]
                .as_str()
                .unwrap()
                .contains(context_reason)
        );
        let with_attachment = context_change.replace(
            "fn another()",
            &format!("// {{test}}`{EXAMPLE}`\nfn another()"),
        );
        if anchor {
            fs::write(
                &book,
                declaration.replace(
                    "{example} ready_case\n",
                    "{example} ready_case\n:test: src/lib.rs#fn[another]\n",
                ),
            )
            .unwrap();
        } else {
            fs::write(&source, &with_attachment).unwrap();
        }
        run();
        let attached = common::subject_record(
            &fixture
                .project
                .join("evidence/requirements.ready_case.json"),
        );
        assert!(
            attached["rationale"]
                .as_str()
                .unwrap()
                .contains(attachment_reason)
        );
        fs::write(book, declaration.replace("returns one", "returns two")).unwrap();
        fs::write(
            source,
            context_change.replace("helper();", "helper(); log();"),
        )
        .unwrap();
        run();
        let changed = common::subject_record(
            &fixture
                .project
                .join("evidence/requirements.ready_case.json"),
        );
        assert_eq!(changed["determination"], false);
        assert!(
            changed["rationale"]
                .as_str()
                .unwrap()
                .contains(changed_reason)
        );
        let requests = server.finish();
        let helper_result = requests[3].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            helper_result.contains("fn helper() { log(); assert_eq!(ready(), 1); }"),
            "{helper_result}"
        );
        let (_, only_context) = opening(&requests[2].body);
        assert!(
            only_context.contains("secondary inputs only") && only_context.contains("fn[helper]"),
            "{only_context}"
        );
        let (system, relationships) = opening(&requests[4].body);
        for instruction in [
            "test coverage of the example",
            "Trust the previous judgment",
            "current bodies only",
            "Do not infer edits",
            "old rationale establishes",
            "assumptions and assertions",
            "changed secondary inputs or attachments, explain their bearing",
            "concrete current evidence or changed obligation, and why it defeats",
            "Otherwise retain the decision",
            "explain which changes mattered",
            "Mandatory-input errors and deterministic validation findings still apply",
            "Do not audit for missed tests",
            "fresh audit",
            "hypothetical alternative",
            "identify the old premise",
            "any premise too vague",
            "Read the current sources",
            "including previously consulted helpers",
            "Do not audit for missed tests, stronger assertions, edge cases or missed annotations on the original facts. Those concerns belong in a fresh audit.",
            "A hypothetical alternative implementation accepted by the same tests is insufficient by itself to invalidate a premise. To reverse, identify the old premise, concrete current evidence or changed obligation, and why it defeats the justification.",
        ] {
            assert!(system.contains(instruction), "{system}");
        }
        assert!(!relationships.contains("secondary inputs only"));
        let payload: Value = common::precedent(&relationships);
        assert_eq!(payload["previous_judgment"], true);
        assert_eq!(payload["previous_rationale"], context_reason);
        assert!(relationships.contains("Ready returns one"));
        let attachment = json!({"role":"test","node":{"Source":{"resource":{"scheme":"repo","location":"src/lib.rs"},"selector":"fn[another]"}}});
        assert!(
            payload["changes"]
                .as_array()
                .unwrap()
                .contains(&json!({"added_attachment":attachment})),
            "{payload}"
        );
        assert!(
            !payload["mandatory_inputs"]
                .to_string()
                .contains("fn[helper]")
        );
        assert!(
            relationships.contains("previous_rationale")
                && relationships.contains("added_attachment")
        );
        assert!(
            relationships.contains("fn[another]")
                && !relationships.contains("primary input contents")
        );
        let (_, mixed) = opening(&requests[5].body);
        for expected in [
            "removed_attachment",
            "fn[another]",
            "criterion source",
            "primary input contents",
            "fn[test_ready]",
        ] {
            assert!(mixed.contains(expected), "{mixed}");
        }
        assert!(!mixed.contains("secondary inputs only"));
        let mixed_payload = common::precedent(&mixed);
        assert!(
            mixed_payload["changes"]
                .as_array()
                .unwrap()
                .contains(&json!({"removed_attachment":attachment})),
            "{mixed_payload}"
        );
        assert!(mixed.contains("Ready returns two"));
    }
}

// {test}`requirements.authoring.submission.criteria`
// {test}`requirements.authoring.assessment_kind.current_criterion`
#[test]
fn author_completes_an_independent_criterion_pair_using_its_current_member() {
    let server = Server::script(vec![successful_review(); 3], true, || {});
    let fixture = Fixture::new(&server.endpoint);
    let author = || {
        let output = fixture.run(&["author", SUBJECT]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&fs::read(&fixture.evidence).unwrap()).unwrap()
    };
    let first = author();
    let accepted = &first["criterion_files"]["behavioral"];
    assert!(accepted.is_string());
    let criterion = fixture
        .evidence
        .parent()
        .unwrap()
        .join("criteria")
        .join(fixture.evidence.file_stem().unwrap())
        .join("behavioral")
        .join(format!("{}.json", accepted.as_str().unwrap()));
    let criterion_before = fs::read(&criterion).unwrap();
    let recorded: Value = serde_json::from_slice(&criterion_before).unwrap();
    assert!(!recorded["dependencies"].as_array().unwrap().is_empty());
    let partial = json!({"format_version":3,"criterion_files":{"behavioral":accepted}});
    fs::write(&fixture.evidence, serde_json::to_vec(&partial).unwrap()).unwrap();
    let completed = author();
    assert_eq!(fs::read(&criterion).unwrap(), criterion_before);
    assert_eq!(completed["criterion_files"]["behavioral"], *accepted);
    assert_eq!(completed["review_context"]["reused"], json!(["behavioral"]));
    assert!(completed["criterion_files"]["structural"].is_string());
    let requests = server.finish();
    let (system, _) = opening(&requests[2].body);
    assert!(system.contains("implementation roots"));
}

// {test}`requirements.ci.authoring_inputs`
#[test]
fn a_renewed_criterion_records_current_reads_and_drops_precedent_only_inputs() {
    let read = |name| {
        reply(vec![call(
            "helper",
            "read_node",
            json!({"path":"src/lib.rs","location":name}),
        )])
    };
    let server = Server::start(vec![
        read("fn[old_check]"),
        successful_review(),
        read("fn[current_check]"),
        successful_review(),
    ]);
    let fixture = Fixture::new(&server.endpoint);
    let source = fixture.project.join("src/lib.rs");
    let original = "// {test}`requirements.ready`\nfn ready_test() { check(); }\nfn old_check() { assert!(ready()); }\nfn current_check() { assert!(ready()); }\n";
    fs::write(&source, original).unwrap();
    assert!(fixture.run(&["author", SUBJECT]).status.success());
    fs::write(
        &source,
        original.replace(
            "fn old_check() { assert!",
            "fn old_check() { log(); assert!",
        ),
    )
    .unwrap();
    assert!(fixture.run(&["author", SUBJECT]).status.success());
    let requests = server.finish();
    let (system, subject) = opening(&requests[2].body);
    assert!(system.contains("Trust the previous judgment"));
    let payload = common::precedent(&subject);
    assert!(payload["changes"].to_string().contains("fn[old_check]"));
    assert!(
        !payload["mandatory_inputs"]
            .to_string()
            .contains("fn[old_check]")
    );
    let record = common::subject_record(&fixture.evidence);
    for section in [
        &record["inputs"],
        &record["dependencies"],
        &record["criteria"]["behavioral"]["dependencies"],
    ] {
        let observed = section.to_string();
        assert!(
            observed.contains("fn[current_check]") && !observed.contains("fn[old_check]"),
            "{observed}"
        );
    }
    let structural = record["criteria"]["structural"]["dependencies"].to_string();
    assert!(!structural.contains("fn[current_check]") && !structural.contains("fn[old_check]"));
}

// {test}`requirements.authoring.adaptive.acknowledgments`
#[test]
fn adaptive_routes_own_site_and_citation_acknowledgments_by_review_scope() {
    for (subject, model, result, outside_site) in [
        (
            SUBJECT,
            "gpt-5.4-mini",
            json!({"status":"success","rationale":"The distributed obligation is supported."}),
            false,
        ),
        (
            "sites:requirements.ready/src/lib.rs#fn[ready]",
            "gpt-6.1-sol",
            json!({"applies":true,"determination":true,"rationale":"The site satisfies the obligation."}),
            false,
        ),
        (
            "citations:src/lib.rs#fn[ready]",
            "gpt-5.4-mini",
            json!({"determination":true,"rationale":"The citation is consistent."}),
            false,
        ),
        (
            SUBJECT,
            "gpt-6.1-sol",
            json!({"status":"success","rationale":"The distributed obligation is supported."}),
            true,
        ),
    ] {
        let server = Server::start(vec![json!({
            "id":"resp_scope", "object":"response", "status":"completed", "model":"mock",
            "output":[{"type":"function_call","id":"fc_scope","call_id":"scope","name":"submit_result","arguments":json!({"result":result}).to_string(),"status":"completed"}],
            "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}
        })]);
        let fixture = Fixture::new(&server.endpoint);
        fs::write(fixture.project.join("md/requirements.md"), ":::::{req} ready\nEvery public function must return one.\n::::{sites} functions\n```yaml\nlanguage: rust\nrule: { kind: function_item, regex: '^pub fn ready' }\nmatch: ['pub fn ready() {}']\nno_match: ['fn other() {}']\n```\n::::\n:::::\n").unwrap();
        fs::write(fixture.project.join("src/lib.rs"), "pub fn ready() -> u8 {\n// :::{fixme} requirements.ready\n// :github: example/app#125\n// The return value has no boundary test.\n// :::\n// {cite}`requirements.ready`\n1\n}\n").unwrap();
        fs::write(fixture.config.join("habeas/config.toml"), format!("version = 1\n[authoring]\ndefault = 'api'\n[authoring.configs.api]\nbackend = 'openai'\nmodel = 'adaptive'\npolicy = 'once'\nendpoint = '{}'\napi_key_env = 'HABEAS_TEST_MODEL_KEY'\n", server.endpoint)).unwrap();
        if outside_site {
            let path = fixture.project.join("src/lib.rs");
            let original = fs::read_to_string(&path).unwrap();
            fs::write(path, format!("{original}\n// ::::{{fixme}} requirements.ready\n// :github: example/app#126\n// The outside-site test has no assertion.\n// ::::\nfn outside_test() {{}}\n")).unwrap();
        }
        let output = fixture.run(&["author", subject]);
        assert!(output.status.success(), "{subject}: {output:?}");
        let requests = server.finish();
        assert_eq!(requests.len(), 1, "{subject}");
        assert_eq!(requests[0].body["model"], model, "{subject}");
    }
}

// {test}`requirements.authoring.stale_reassessment.retention`
// {test}`requirements.authoring.mandatory_inputs`
#[test]
fn stale_precedent_keeps_mandatory_input_access_checks() {
    for prior in [json!(true), json!({"FIXME":["example/app#125"]})] {
        let server = Server::start(vec![reply(vec![call(
            "initial",
            "submit_result",
            json!({"result":definition_result(prior.clone(), "Prior judgment.")}),
        )])]);
        let fixture = Fixture::new(&server.endpoint);
        fs::write(
            fixture.project.join("md/requirements.md"),
            ":::{req} ready\n:test: src/lib.rs#fn[ready_test]\nThe check MUST be ready.\n:::\n",
        )
        .unwrap();
        assert!(fixture.run(&["author", SUBJECT]).status.success());
        assert_eq!(server.finish().len(), 1);
        let before = fs::read(&fixture.evidence).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = fixture.config.join("habeas/config.toml");
        let text = fs::read_to_string(&config).unwrap();
        let endpoint = text
            .lines()
            .find(|line| line.starts_with("endpoint = "))
            .unwrap();
        fs::write(
            &config,
            text.replace(
                endpoint,
                &format!("endpoint = 'http://{}'", listener.local_addr().unwrap()),
            ),
        )
        .unwrap();
        fs::write(fixture.project.join(".gitignore"), "src/lib.rs\n").unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        assert!(!output.status.success(), "{output:?}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("src/lib.rs"), "{diagnostic}");
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
        assert_eq!(fs::read(&fixture.evidence).unwrap(), before);
    }
}

// {test}`requirements.authoring.stale_reassessment.retention`
// {test}`requirements.authoring.submission.acceptance`
#[test]
fn stale_precedent_keeps_deterministic_submission_validation() {
    for prior in [json!(true), json!({"FIXME":["example/app#125"]})] {
        let server = Server::start(vec![
            reply(vec![call(
                "initial",
                "submit_result",
                json!({"result":definition_result(prior.clone(), "Prior judgment.")}),
            )]),
            reply(vec![call(
                "invalid",
                "submit_result",
                json!({"result":{"status":"success","rationale":"Current review.","unexpected":true}}),
            )]),
            json!({"__http_status":400,"error":"fixture stops after rejected submission"}),
        ]);
        let fixture = Fixture::new(&server.endpoint);
        assert!(fixture.run(&["author", SUBJECT]).status.success());
        let before = fs::read(&fixture.evidence).unwrap();
        let source = fixture.project.join("src/lib.rs");
        let text = fs::read_to_string(&source).unwrap();
        assert!(text.contains("fn ready_test() {}"));
        fs::write(
            &source,
            text.replace("fn ready_test() {}", "fn ready_test() { ready(); }"),
        )
        .unwrap();
        let output = fixture.run(&["author", SUBJECT]);
        assert!(!output.status.success(), "{output:?}");
        assert_eq!(fs::read(&fixture.evidence).unwrap(), before);
        let requests = server.finish();
        assert_eq!(requests.len(), 3);
        let (system, _) = opening(&requests[1].body);
        assert!(system.contains("Trust the previous judgment"));
        let feedback = requests[2].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(feedback["role"], "tool");
        assert!(
            feedback["content"].as_str().unwrap().contains("unexpected"),
            "{feedback}"
        );
    }
}

// {test}`requirements.authoring.persistence.precedent`
#[test]
fn stale_review_persists_the_supplied_retained_or_overturned_decision() {
    for site in [false, true] {
        for retained in [false, true] {
            let answer = |determination, rationale| {
                let mut result = json!({"determination":determination,"rationale":rationale});
                if site {
                    result["applies"] = json!(true);
                }
                reply(vec![call(
                    "submit",
                    "submit_result",
                    json!({"result":result}),
                )])
            };
            let server = Server::start(vec![
                answer(true, "Original fixture explanation."),
                answer(retained, "Selected fixture explanation."),
            ]);
            let fixture = Fixture::new(&server.endpoint);
            fs::write(fixture.project.join("md/requirements.md"), ":::::{req} ready\nEvery public function must return one.\n::::{sites} functions\n```yaml\nlanguage: rust\nrule: { kind: function_item, regex: '^pub fn ready' }\nmatch: ['pub fn ready() {}']\nno_match: ['fn other() {}']\n```\n::::\n:::::\n").unwrap();
            let source = fixture.project.join("src/lib.rs");
            fs::write(
                &source,
                "// {cite}`requirements.ready`\npub fn ready() -> u8 { 1 }\n",
            )
            .unwrap();
            let (selection, path) = if site {
                (
                    "sites:requirements.ready/src/lib.rs#fn[ready]",
                    "evidence/sites/requirements.ready/src/lib.rs/fn[ready].json",
                )
            } else {
                (
                    "citations:src/lib.rs#fn[ready]",
                    "evidence/citations/src/lib.rs/fn[ready].json",
                )
            };
            assert!(fixture.run(&["author", selection]).status.success());
            fs::write(
                &source,
                "// {cite}`requirements.ready`\npub fn ready() -> u8 { 1_u8 }\n",
            )
            .unwrap();
            let output = fixture.run(&["author", selection]);
            assert!(output.status.success(), "{output:?}");
            let record: Value =
                serde_json::from_slice(&fs::read(fixture.project.join(path)).unwrap()).unwrap();
            let decision = &record["review_context"]["decisions"]["review"];
            assert_eq!(record["determination"], retained);
            assert_eq!(decision["previous_judgment"], true);
            assert_eq!(
                decision["decision"],
                if retained { "retained" } else { "overturned" }
            );
            assert_eq!(decision["rationale"], "Selected fixture explanation.");
            let requests = server.finish();
            assert_eq!(requests.len(), 2);
            assert!(prompt_text(&requests[1].body).contains("Trust the previous judgment"));
        }
    }
}
