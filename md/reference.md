# How it works

Habeas reads requirements from an mdBook and evidence from JSON files in the same repository. `habeas coverage` checks the evidence; `mdbook build` renders links to it.

## Requirements

Write a colon-fenced `{req}` directive in a book chapter. For example, in `md/requirements.md`:

```text
:::{req} check
The CLI MUST report invalid arguments.
:::
```

The chapter path is part of the requirement's name, so this one is `requirements.check`. Everything between the opening and closing fences is its body, including headings and other Markdown.

## Examples

An example is a separate named definition for a concrete case. State the situation, action, and expected result, and reference the requirement it illustrates: `{cite}` makes the requirement context for the example's own assessment, while `{test}` makes the example part of the requirement's assessment. An example may use both. This book contains a working example:

:::{example} cli.unknown_command
Running `habeas unknown` fails with a nonzero exit status and prints a usage message. {cite}`requirements.cli.invocation`
:::

Its full name is `reference.cli.unknown_command`. The `unknown_command_fails_with_usage` integration test targets it with `{test}` followed by the backtick-delimited full name. The authoring harness records `evidence/reference.cli.unknown_command.json`, including the example's exact body, test source lines, and a rationale explaining how the test covers the case. A passing validation check confirms the references are current; the rationale explains why the tests are adequate.

## Evidence

Run `habeas author --all` to create and refresh evidence for requirements and
examples. The harness writes `evidence/requirements.check.json`
for the requirement above and `evidence/reference.cli.unknown_command.json` for the
example. Each requirement or example evidence file records five fields:

| Field | Meaning |
| --- | --- |
| `requirement` or `example` | The complete body, copied from the corresponding directive. Use the field matching its kind. |
| `determination` | `true`, `false`, or `{"FIXME": ["example/queue#125"]}` for gaps acknowledged by `{fixme}` references. |
| `rationale` | A Markdown explanation of that judgment. |
| `references` | A SHA-256 digest of the definition's reference set: each incoming `{impl}` or `{test}` reference's role, file, and the outline node it belongs to, with the words of a fenced reference's commentary in a source outside the book, plus its `:impl:` and `:test:` anchors. `{cite}` references do not contribute. Adding, removing, or re-roling a reference or anchor, editing its commentary, or moving a reference to another node makes the evidence stale even when no input changed; moving one within its node does not. {cite}`requirements.ci.reference_set` |
| `inputs` | Sources supporting it. Inputs select an outline node of a file, a definition selection, or a terminology definition. |

For each non-distributed requirement, `evidence/<subject>.json` reports the overall judgment. Its `criterion_files` object selects a JSON record for each accepted conversation at `evidence/criteria/<subject>/<criterion>/<digest>.json`. Each record contains its revision, output, and observed dependencies. `habeas author --stdout` includes both records inline under `criteria`.

The criteria are `structural` and `behavioral`. The first checks whether implementation roots
support its stated structural properties. The second checks whether tests adequately check its
behavioral obligations. With either kind of edge absent, it explains why no
evidence of that kind is needed or reports the gap. It derives expected behavior from the requirement and maps
obligations to concrete test inputs and assertions, including relevant boundaries
and failure cases. For an alleged gap, it explains what requirement-violating
behavior the tests would accept, or which asserted expectation contradicts the
requirement. It follows helpers and fixtures before concluding that an assertion
is missing. When another requirement implements part of the subject, the review
checks only that its text carries out that part; that requirement is assessed
separately. Existing exemptions for trivial logic or impractical tests still
apply and must be explained.
For an example, the model reviews whether tests cover its scenario and expected outcomes;
a true judgment requires a covered `{test}` reference. The assessment concerns
the named subject, using referenced requirements and definitions as context.
{cite}`requirements.ci.review_criteria` {cite}`requirements.examples.evidence`

The initial request supplies the requirement or example, its context, and the
source text of its marked tests and test anchors. A non-distributed requirement also receives its implementation
roots, identified separately from its tests. The reviewer follows relevant
helpers with `outgoing_edges` and `read_node`. Reading a source records its
selector and hash.
{cite}`requirements.references.authoring_inputs`
{cite}`requirements.authoring.reference_index`

The model chooses `true` when that review supports the subject and FIXME when
fenced `{fixme}` references to the subject acknowledge every remaining
gap in its task; otherwise it chooses `false` for gaps or missing
information. A plain `FIXME` or `TODO` comment acknowledges nothing. A `{fixme}`
names the definition, may begin with `:github: <owner>/<repo>#<number>` lines
naming the issues that track the gap, and describes the gap in its body:

```text
// :::{fixme} requirements.queue.full
// :github: example/queue#125
// Capacity-zero insertion does not return Full yet and has no test.
// :::
```

The FIXME array lists each issue the acknowledging `{fixme}` references name, as
written after `:github:`, and, for one naming no issue, its body's words joined
by single spaces, with each gap and source location explained in the rationale.
Validation reports a FIXME string that no current `{fixme}` to the subject
could have produced. For a requirement or example assessment, the initial request
supplies acknowledgment comments and issue states without pulling in their
containing implementation source. The reference-set digest covers their
locations and bodies, so editing a `{fixme}` makes the evidence stale.
A named `{fixme}` belongs in sources outside
the book; an unnamed `:::{fixme}` with only `:github:` lines may tie any place,
including a requirement's text, to the issues it names.
{cite}`requirements.ci.outcomes`

An input has exactly one of these forms. A source file input names one node of
the file's outline by its selector and records the node's structural hash; it
stores no source text and no line numbers. Requirements and definition inputs
store the complete raw declaration lines:

```json
{"file":"src/main.rs","item":"fn[main]","hash":"<64 lowercase hex digits>"}
{"requirements":"requirements.cli.*","matches":["requirements.cli.info"],"text":["..."]}
{"definition":"glossary.command","text":["..."]}
```

The empty `item` selects the whole file. Moving a node, editing other nodes, or
editing comments its language profile does not hash, such as ordinary Rust `//`
comments, leaves the input valid; changing its code, or a Rust doc comment,
changes the hash and makes the input stale. The validation error names the file,
the selector, and the node's current line range. Detail pages and `habeas info`
show each node's kind, current line range, and current source text.
{cite}`requirements.ci.outline_inputs` {cite}`requirements.references.structural_hash`

`habeas author --all` captures source text and delegates judgments to the configured
model. The supervising agent fixes reported gaps and reruns the command; it does
not write evidence by hand. A changed input leaves its determination false until
the authoring harness reassesses it.
[Batch authoring](requirements/authoring.md#batch-authoring) {cite}`requirements.ci.schema`

A requirements input takes a definition selection, either a full name or a glob where `*` matches any characters including dots. It includes requirements and named examples, records every matched name, and stores the full raw fenced declarations in sorted name order. Changes to a matched declaration or the match set invalidate the input. {cite}`requirements.ci.requirements_inputs`

Habeas checks that every requirement and example has evidence, that every evidence file names a definition, that recorded requirement and definition text still matches, and that every outline input's hash still matches its node. An example with a true determination also needs a `{test}` reference. Each determination is checked on its own: a false judgment does not fail the definitions its subject implements, tests, or cites. {cite}`requirements.ci.determination`

## Authoring evidence with a model

`habeas author --all` fills in missing, stale, or invalid evidence for
requirements and named examples, their citation reviews, and site reviews, and
deletes orphaned citation and site reviews. Every `habeas author` form works this
way by default: it preserves current records without contacting a
model, including FIXME judgments and current false judgments, and reports how
many selected subjects it skipped as current. When nothing needs assessment, it
succeeds without reading model configuration or credentials. A false judgment is
reassessed when its subject or inputs change. Add `--force` to reassess every
selected subject, current or not; `--stdout` implies `--force`, and
`--stale` selects existing records needing reassessment and `--missing` selects
absent records. These two filters can be combined and work without a subject
or `--all`. Neither can be combined with `--force` or `--stdout`.
[Selecting evidence to refresh](requirements/authoring.md#selecting-evidence-to-refresh) [Batch authoring](requirements/authoring.md#batch-authoring)

```sh
habeas author --all --force
habeas author requirements.check --force
```

A failed requirement or example review lists each correction with its reason.
For a missing `{test}` or `{impl}` reference, Habeas checks that the assessor
observed the target item and that it still matches, then inserts the marker.
It reports manual work and unapplied corrections and pauses that subject for
the rest of the run. After a write, it reassesses affected subjects, including
previously current reviews outside the initial selection. Further additions can
trigger further rounds. An existing marker or a stale selector alone ends the
round without another assessment. Use `--stdout` to inspect a single review and
its proposed corrections before making edits.
[Applying corrections and reassessing subjects](requirements/authoring.md#applying-corrections-and-reassessing-subjects)

Each assessment
gets its own conversation and usage record. Successful results are kept if
another assessment fails; the command reports failures and exits unsuccessfully.
A completed false judgment is saved and remains a validation failure.
[Batch authoring](requirements/authoring.md#batch-authoring)

In a terminal, inspection shows a progress bar for each phase once its amount of
work is known, with a phase label and completed/total checks. Discovery uses a
spinner until a total is available. During authoring, the bar shows elapsed time, finished/total,
active and queued assessments, and separate `true`, `false`, `FIXME`, and error
counts. Progress measures work finished; a false judgment still fails validation.
The bar appears on stderr, leaving the stdout summary unchanged. Redirected
stderr keeps the plain reports; `TERM=dumb` also uses plain output. `NO_COLOR`
keeps the progress display without color. [Progress displays](requirements/authoring.md#progress-displays)

Completed `true` assessments do not print individual completion lines. Each
`false` judgment prints its subject and outcome on stderr so it can be followed
up. FIXME notices, authoring errors, and the aggregate summary remain visible.
Add `-v` or `--verbose` to include each false judgment's stored rationale,
without input snapshots or additional inference:

```sh
habeas author --all --config cloud -v
habeas author requirements.ci.outline_inputs --verbose
```

This also works with `--stdout`: stdout remains evidence JSON and the verbose
rationale goes to stderr. [Completion reports](requirements/authoring.md#completion-reports)

Transient provider token/request throttling is retried automatically with
exponential backoff and jitter, honoring `Retry-After` when the provider exposes
it. Each assessment’s usage record counts provider attempts, retries, and failed attempts, and summarizes reported token usage. Retrying gives up once a request has been failing for a minute, and
the error names the last failure; Ctrl-C interrupts waiting. Requests that exceed a model's input/context limit still fail
because waiting cannot make that request fit. [Retrying provider requests](requirements/authoring.md#retrying-provider-requests)

`habeas author <full-name>` assesses one requirement or example, records the
source inputs delivered to the model, and writes its judgment to the usual
evidence file. `author-evidence` remains an alias. The model uses `list_sources` to discover files,
`outline_source` to inspect their structure, and `read_node` to read one node and see its children.
`lookup_requirements` finds requirement and example nodes. `outgoing_edges` follows
relationships such as implementation and test sites. `search_text` and
`search_structure` return excerpts clipped to the matching outline item. Search results have UUIDs and their
entries have short tags. Before submitting, the model uses `finish_search`
to select snippets it used to justify its conclusion without an additional
read; an empty selection still closes the search. Selected items are recorded
as evidence dependencies without requiring full-source delivery. Submission
is rejected until every delivered search is finished, including empty results
and individual search pages. An explicit `outgoing_edges` inspection records the relationship the agent followed. No tool gives the model line numbers:
every location it sees is a file and outline selector, which is also how its
rationale cites code. {cite}`requirements.authoring.no_line_numbers`

Choose a model that supports tool calls, on Amazon Bedrock, OpenAI, or an accessible
Ollama server. The server can run on another machine; Habeas does not need a GPU.
[Selecting subjects](requirements/authoring.md#selecting-subjects) {cite}`requirements.authoring.provider`
{cite}`requirements.sdk.graph.search.search_text.mcp`
{cite}`requirements.sdk.graph.validation-context.outline_source.behavior`
{cite}`requirements.authoring.reference_index`

Authoring uses the SDK’s project source rules. You can read and search a new
file before staging it. Project `.gitignore` files, including nested rules and
exceptions, control visibility. The SDK excludes Git metadata and files outside
the project, including symlinks to those files. An unavailable mandatory input
stops that assessment before inference. A failed tool read returns its error to
the reviewer and the assessment continues.
{cite}`requirements.authoring.source_tools`
{cite}`requirements.authoring.read_denial`
{cite}`requirements.authoring.read_denial.mandatory`
{cite}`requirements.authoring.tool_descriptions.special_cases`

Source text sent to the model, and source text shown on book detail pages and by
`habeas info`, uses the same redaction rules in every file, including configuration files. Text
matching one of the built-in credential rules of the
[`secretshape`](https://docs.rs/secretshape) crate, such as a provider-prefixed
token or a PEM private key header, is replaced, extended through adjacent
whitespace-separated text that looks random, such as the body of a private key.
Random-looking text alone, such as a hex digest, is never redacted. Each
replacement reads `[REDACTED:<kind>]`, naming the matching rule, and keeps the
replaced text's line breaks, so line numbers do not change. Outlines are built from
the original file, and structural hashes use the redacted text, so evidence does
not depend on a recognized credential's value. Habeas pins its `secretshape` version;
upgrading it is a deliberate change that may alter redaction and hashes.
{cite}`requirements.authoring.redaction`

Habeas reads two configuration files, and you create and edit both by hand with a
text editor; there is no configuration-management command, and Habeas never
creates, repairs, or rewrites them. The user file, described below, holds
settings that apply across projects. A workspace file named `habeas.toml` holds
settings for the directory containing it and its descendants. Both are UTF-8 TOML.
Each must start with the schema version `version = 1`; any other version is
rejected. Apart from `version`, the top level may contain only feature tables:
`[authoring]` in either file, and `[evidence]` in `habeas.toml`. Unknown keys,
wrongly typed values, and invalid TOML are reported with the file and setting.
A file containing only `version = 1` is valid and configures nothing. The
[common data structures](requirements/configuration.md#common-data-structures)
describe this schema in full. To remove an optional setting or selection, delete
its key or table; omitted settings use their documented defaults.
{impl}`requirements.configuration.documentation`

The nearest enclosing `habeas.toml` supplies workspace settings. Relative paths
in this file use its directory as their base. This complete example selects a
user configuration named `cloud` and allows a generated directory except for one
subtree:

```toml
version = 1

[authoring]
default = "cloud"

[evidence]
allow = ["generated"]
disallow = ["generated/private"]
```

When checking saved evidence inputs, disallow wins if both rules match. Paths name literal
files or directory subtrees, not globs. Absolute paths can allow external inputs.
Replace `generated` and `generated/private` with your own paths. Add or delete
entries in either array to change the policy. An omitted `allow` or `disallow`
means an empty list; delete the whole `[evidence]` table to restore the default
evidence validation rules, or the `[authoring]` table to use only user settings.
{impl}`requirements.configuration.documentation`
Workspace files can also define `[authoring.configs.<name>]` records, which
replace same-named user records as a whole. No ancestor workspace files are
merged. Selection order is `--config`, the user's per-project selection, workspace
default, then user default.
{cite}`requirements.configuration.workspace_location`
{cite}`requirements.configuration.evidence_paths`
[Authoring configuration](requirements/authoring.md#configuration)

Habeas can validate saved evidence that names an existing Cargo build-script
output, including a discoverable external build directory. For new authoring,
put generated sources inside the project and make them visible to the SDK.
{cite}`requirements.authoring.generated_inputs`

Create and edit `$XDG_CONFIG_HOME/habeas/config.toml`, or
`$HOME/.config/habeas/config.toml` when XDG_CONFIG_HOME is absent, empty, or
relative. On Windows, use `%APPDATA%/habeas/config.toml`. This file is user-local
and is not part of the project. Here is a complete configuration with two choices:
{cite}`requirements.configuration.user_location`
{impl}`requirements.configuration.documentation`
{impl}`requirements.authoring.configuration_documentation`

```toml
version = 1

[authoring]
default = "cloud"

[authoring.configs.cloud]
backend = "bedrock"
model = "MODEL_ID"
aws_profile = "research"
region = "us-east-1"

[authoring.configs.local]
backend = "ollama"
model = "MODEL_TAG"
```

Replace `MODEL_ID` with your available Bedrock model or inference-profile ID,
`research` with your configured AWS profile, `us-east-1` with your region, and
`MODEL_TAG` with a model installed on your Ollama server. Omit `aws_profile` and
`region` to use standard AWS SDK resolution. Ollama defaults to
`http://localhost:11434`; add `endpoint = "http://workstation:11434"` to its table
for a remote server, replacing `workstation` with that server's host name. For
authentication, add `api_key_env = "OLLAMA_API_KEY"` and set that variable outside
the file. This complete user `config.toml` uses a remote, authenticated Ollama server;
replace `MODEL_TAG`, `workstation`, and `OLLAMA_API_KEY` as above:

```toml
version = 1

[authoring]
default = "local"

[authoring.configs.local]
backend = "ollama"
model = "MODEL_TAG"
endpoint = "http://workstation:11434"
api_key_env = "OLLAMA_API_KEY"
```

Delete `endpoint` to return to the local default, or `api_key_env` to send no key.
Profiles and environment references are preferred. Literal Bedrock
`credentials` or Ollama `api_key` values are supported but not recommended in
workspace files; see the [credential examples](requirements/authoring.md#editing-the-file).
When a model reads a configuration file as source, it can see literal values
that the built-in credential rules do not recognize. Validation reports a workspace `habeas.toml` in the Git index that
contains literal credentials, naming the file and its credential settings,
because committed credentials leak; keep such a file untracked or use credential
sources instead.
[Authoring configuration](requirements/authoring.md#configuration)
{impl}`requirements.authoring.credentials`

Run from the project:

```sh
habeas author --all
habeas author --all --config local
```

For a single requirement or example, replace `requirements.check` with its full name:

```sh
habeas author requirements.check
habeas author requirements.check --config local
habeas info requirements.check
```

Use `--stdout` to emit the evidence JSON followed by a newline without creating
or changing evidence files or directories. The completion summary, usage-record
path, and diagnostics go to stderr, so stdout can be redirected or piped:

```sh
habeas author requirements.check --stdout > /tmp/assessment.json
```

All three judgments (`true`, `false`, and FIXME) produce evidence JSON. An
assessment that fails before accepting a valid judgment emits no evidence JSON.
`--stdout` is available for one named subject; it cannot be combined with `--all`.
Usage is still recorded outside the project, with `evidence_output` identifying
the selected `file` or `stdout` destination and `evidence_written` reporting
whether the write succeeded.
{cite}`requirements.authoring.invocation`
{cite}`requirements.authoring.submission`
{cite}`requirements.authoring.persistence` {cite}`requirements.authoring.persistence.destination`
{cite}`requirements.authoring.usage_storage`

Change `authoring.default` in the user file to switch the default, or add a
per-project selection using its canonical absolute path. In this complete user
`config.toml`, replace `/absolute/path/to/project` with that path and `MODEL_TAG` as above:

```toml
version = 1

[authoring.configs.local]
backend = "ollama"
model = "MODEL_TAG"

[authoring.projects."/absolute/path/to/project"]
config = "local"
```

The invocation's `--config` wins over that project selection, which wins over the
default. Remove the project table or default field to remove a selection. Delete
a configuration's table to remove it, updating selections that named it. Provider
inference options go under `[authoring.configs.<name>.options]`; supported keys
depend on the provider, and cannot replace the model, prompt, or tools. See the
[configuration reference](requirements/authoring.md#configuration) for the full
format. {cite}`requirements.authoring.configuration_storage`
{impl}`requirements.authoring.configuration_documentation`
{impl}`requirements.configuration.documentation`

Bedrock runs assessments concurrently by default, using the available logical CPU
count. Ollama runs one at a time. Override either default with a positive
`concurrency` value alongside `backend` and `model` in its configuration table.
In this complete user `config.toml`, replace `MODEL_ID` as above; delete `concurrency` to
restore the default:

```toml
version = 1

[authoring.configs.cloud]
backend = "bedrock"
model = "MODEL_ID"
concurrency = 4
```

Four is an example, not a fixed default. Authoring uses asynchronous tasks on a
fixed worker thread pool and limits simultaneous assessments to this value.
Lower it if Bedrock reports throttling, then rerun `habeas author --all` to work
on records that still need attention. {cite}`requirements.authoring.concurrency`
{impl}`requirements.configuration.documentation`

For Bedrock, put the Converse names `temperature`, `maxTokens`, `topP`, and
`stopSequences` directly in that options table. Habeas maps them to Converse's
`inferenceConfig`; other keys become model-specific `additionalModelRequestFields`.
Use these flat keys without an `inferenceConfig` wrapper. For example, in this
complete user `config.toml` (replace `MODEL_ID` as above):

```toml
version = 1

[authoring.configs.cloud]
backend = "bedrock"
model = "MODEL_ID"

[authoring.configs.cloud.options]
temperature = 0.25
maxTokens = 321
topP = 0.75
stopSequences = ["END"]
```

These values are illustrative choices, not Habeas defaults. Omit any setting to
leave it to the provider, except `maxTokens`: without it, each Bedrock request
asks for at most 16,384 output tokens. A configured `maxTokens` is used as given;
raise it when a model's answers are cut off, and keep it above any thinking
budget set in the model-specific fields. When a response is cut off at the
limit, Habeas runs none of its tool calls and continues the conversation once,
asking for a shorter rationale; a second cut-off response fails the assessment
as incomplete. {cite}`requirements.authoring.output_limit` For Ollama, native options such as `num_ctx` and `seed`
go in the same options table; Rig places them in Ollama's native request.
{cite}`requirements.authoring.configuration_storage`
{cite}`requirements.authoring.rig_configuration_mapping`
{impl}`requirements.configuration.documentation`

The command reports the evidence destination and usage-record path. Usage
metadata is kept under `$XDG_STATE_HOME/habeas/authoring/usage`, falling back to
`$HOME/.local/state/habeas/authoring/usage`; Windows uses
`%LOCALAPPDATA%/habeas/state/authoring/usage`. Ordinary CI validation, status, and
book rendering remain deterministic and do not require model configuration or
credentials. [Usage history](requirements/authoring.md#usage-history)
{cite}`requirements.authoring.deterministic_validation` {impl}`requirements.configuration.state_location`

`habeas author` and `habeas status` read GitHub issues, authenticating with
`GITHUB_TOKEN` when it is set, through a cache in the `github` directory of the
same state root: `$XDG_STATE_HOME/habeas/github`, falling back to
`$HOME/.local/state/habeas/github`, or `%LOCALAPPDATA%/habeas/state/github` on
Windows. Each issue `<owner>/<repo>#<number>` is one JSON file,
`<owner>+<repo>+<number>.json`, recording the `issue`, the GitHub `api` it was
read from, the Unix time it was `fetched` in seconds, and its `state` (`open`,
`closed`, or `missing`) and, for an issue that exists, its redacted `title` and
`body`. An entry less than an hour old is reused; a failed read is not cached.
Deleting the directory only forces fresh reads. When the state root cannot be
determined or lies inside the project repository, issues are read without a
cache, so nothing is written there.
[Model tools](requirements/authoring.md#model-tools) {impl}`requirements.configuration.state_location`

{impl}`requirements.configuration.state_location`

### Assessment policy

Every `habeas author` form assesses its subjects under an assessment policy,
`confirm` or `once`. `--policy <name>` selects it for one run; otherwise the
selected configuration's `policy` applies, and otherwise `confirm`. This
complete user `config.toml` sets `once` for a `local` configuration; replace
`MODEL_TAG` with the exact Ollama model tag, and the same table can appear in a
workspace `habeas.toml`:

```toml
version = 1

[authoring.configs.local]
backend = "ollama"
model = "MODEL_TAG"
policy = "once"
```

Under `confirm`, a first `false` finishes the assessment. A first `true` or
FIXME gets an independent second assessment. Habeas records `false` over FIXME
and FIXME over `true`, together with the selected assessment's explanation.
A tie selects the first assessment, except that a site review selects `applies`
true when applicability differs. When the judgments or site applicability differ,
the recorded rationale explains the disagreement and `habeas status --verbose` lists it
under “Disagreements”. Each assessment has its own usage record.

Under `once`, each subject gets a single assessment per round, which uses fewer tokens and
less time, such as with a slow local model. The completion report names the
policy used, and each usage record identifies it in `policy`. An unknown policy
name is rejected. {cite}`requirements.authoring.policy`

```sh
habeas author --all --policy once
habeas author requirements.check --policy confirm
```

A disagreement is a finding, not noise to retry away: the requirement, code, or
tests leave a gap one reviewer found or a reading the reviewers took
differently. Close the gap, or tighten the requirement text, rather than
rerunning for a different determination.
{cite}`requirements.authoring.confirmation` {cite}`requirements.authoring.confirmation.selection` {cite}`requirements.authoring.confirmation.disagreement` {cite}`requirements.cli.flip_guidance`

### Live Bedrock tests

`habeas coverage` includes a live Bedrock integration test. It skips with a visible
warning in CI or when the AWS SDK cannot load credentials. Outside CI, a missing
Bedrock authoring configuration fails the test. A skip returns successfully, so
Cargo displays `ok` rather than `ignored`. Once credentials load, provider and
authoring errors fail the test. Local runs with credentials make billable model
requests and retain their usage records in the usual user state directory.

Run just these tests with:

```sh
cargo habeas coverage -- --test live_bedrock
```

The live test uses the project's or user's selected Bedrock configuration,
falling back to the first named Bedrock configuration in name order. To select
one explicitly:

```sh
HABEAS_LIVE_CONFIG=sonnet cargo habeas coverage -- --test live_bedrock
```

The test uses a temporary project and stdout evidence output, leaving the
checkout's evidence unchanged. Any set `CI` environment variable disables live
testing before configuration or credential lookup, even if credentials are
available. For example, `CI=1 cargo habeas coverage` runs the suite without live inference.
{cite}`requirements.integration.live_bedrock_test`

## References

Source files and book chapters can mark lines as implementing, citing, or testing a requirement or example:

```text
{impl}`requirements.check`
{cite}`requirements.check`
{test}`requirements.check`
{test}`reference.cli.unknown_command`
```

Each reference must name an existing requirement or example, or a built-in definition, and is a directed edge between its source and that definition. Choose the role by what the source does:

- `{impl}`: the source implements part of the definition. It makes a decision, performs a check, produces an output, or handles a case the definition specifies. Calling code that implements a definition, or producing a result a caller uses to meet it, is not implementing it. A requirement that refines another requirement's obligation can `{impl}` it. A convention for every output of a kind, such as every validation error, is implemented by the code that carries it out as a whole.
- `{test}`: the source is designed to verify behavior the definition specifies, either a test through its scenario and assertions, or a named example through its concrete case.
- `{cite}`: the source relies on, supports, or refers to the definition without implementing or testing it.

Only requirements and examples are assessed. `{impl}` and `{test}` point from
the definition to the source. Tests are supplied to the assessment and their
reference lines must be covered by recorded inputs. Implementation references
help readers and agents find the code; the assessment requests implementation
source only to answer a specific question. `{cite}` points from the source to
the definition: a citing requirement or example receives the cited declaration
as context. In the book, references and definitions become linked badges.
{cite}`requirements.references.roles` {cite}`requirements.references.evidence_coverage` {cite}`requirements.references.authoring_inputs`

Habeas builds its reference graph from the files currently in the project directory. A reference in a new file counts immediately. Discovery honors the project's `.gitignore` files, including nested rules and exceptions. It skips the project-root `book` and `evidence` directories, Git metadata, `target` directories at any depth, and paths your `[evidence]` configuration disallows.
{cite}`requirements.references.discovery` {cite}`requirements.cli.status`

### Choosing references

For each definition a source item could reference, choose by this procedure. An item may carry several references.

1. If the item is a test designed to verify the definition, use `{test}`. Every test source item needs at least one `{test}` annotation of its own. Helpers reached from that test need no reference of their own. {cite}`requirements.references.coverage.tests`
2. A root demonstrating a stated structural obligation should carry `{impl}`. You can add it while writing the code or when a structural reviewer recommends it. A reviewer follows calls, types, and trait implementations from the marked roots. Helpers reached that way need no separate marker. {cite}`requirements.references.structural_markers`
3. Otherwise, if the item should be re-checked or kept in sync when the definition changes, use `{cite}`.

Other source items need no annotation or recorded assessment read merely to
account for their existence. Assessments still inspect relevant helpers, and
execution-coverage obligations continue to apply.
For internal code, state any invariant worth checking, such as a cache that must
not change results, as an ordinary requirement and implement it. Do not write
grouping requirements that state no checkable obligation just to give internal
helpers something to reference.
{cite}`requirements.references.procedure` {cite}`requirements.cli.internal_detail_guidance`

### Fenced references and commentary

Any reference can instead be written in fenced form to attach commentary: an opening line of three or more colons followed by the role and the name, the commentary, and a closing line of at least as many colons. The edge is the same as the inline form's. In Markdown, the commentary is Markdown, and the book renders the badge followed by it:

```text
:::{impl} requirements.check
Reports every invalid argument, not only the first.
:::
```

In a source comment, Habeas recognizes the fence lines after removing each line's comment delimiters, such as `//`, `///`, `#`, or a block comment's leading `*`. Both fences must lie in one comment run: consecutive comment lines with no other source between them. A fence that does not close within its comment run, or before the end of a Markdown or plain-text file, is a validation error. The reference belongs to the node its comment run belongs to.

```rust
// :::{cite} requirements.check
// The parser here must keep accepting what the check reports as valid.
// :::
fn parse_arguments() {}
```

A fenced reference inside a `{req}` or `{example}` closes at the first colon-only line with as many colons, which would also close a directive opened with the same number. Give the outer directive a longer fence:

```text
::::{req} check
The CLI MUST report invalid arguments.

:::{cite} requirements.cli.invocation
Usage errors use the same report.
:::
::::
```

For an `{impl}` or `{test}` reference in a source outside the book, the words of its commentary are part of the definition's reference set, so editing them makes that definition's evidence stale; reflowing them does not. In the book, commentary is part of the declaration text instead.
{cite}`requirements.references.roles` {cite}`requirements.ci.reference_set` {cite}`requirements.references.book_badges`

### Built-in definitions

Built-in definitions are named `habeas:<name>` and are available in every project without a declaration. Each has fixed text and permits only certain roles. Validation reports references that violate the built-in's role or form. Project definitions cannot use names beginning with `habeas:`.
{cite}`requirements.references.builtin_definitions` {cite}`requirements.references.builtin_definitions.reference_validation` {cite}`requirements.references.builtin_definitions.reserved_names`

Built-ins have no definition evidence files and do not appear in the requirements index or `habeas status`. In the book, a reference to a built-in renders as an unlinked badge whose hover text gives the built-in's full text.
{cite}`requirements.references.builtin_definitions.evidence` {cite}`requirements.references.builtin_definitions.listings` {cite}`requirements.references.builtin_definitions.book_badge`

The built-in `habeas:validate` has this text

> The project’s Cargo integration test must call `habeas::validate()` to check its requirements and evidence.

`habeas setup` places `` // {test}`habeas:validate` `` on the generated integration test. Rerun setup to annotate an unchanged test from an earlier version. If you customized the test, add the annotation to the function that calls `habeas::validate()`. {cite}`requirements.cli.setup.validation_test`

The built-in `habeas:util` has this text:

> Cite this on an item that serves other code, including code outside the
> project such as a library calling a trait implementation it requires, and
> carries out no requirement or example itself: it has no obligations and no
> end-user-observable behavior of its own. A review that reaches it from a root judges what it does
> as part of that root.

Only `{cite}` may reference it, inline or fenced, with or without commentary:

```rust
// {cite}`habeas:util`
fn split_lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}
```

This citation is optional. An item whose only citations are of `habeas:util`
needs no citation review; a review that reaches it from a root considers it as
part of that root's assessment.
{cite}`requirements.references.builtin_definitions` {cite}`requirements.references.util`

The built-in `habeas:coverage` has this text:

> Cite this on a source file or explicitly declared function to propose a
> coverage exception. Explain in prose why the item's incomplete execution
> coverage is acceptable. Put the explanation in fenced citation commentary
> or Rust doc comments included in the source item's assessed input. An ordinary
> non-doc comment alone does not supply a tracked justification. The reason
> must be substantive; difficulty alone is not a justification.
> On a file's root item, the exception excuses only
> that file's 80% instrumented-line threshold, including absent measurement
> of its executable code. On an explicit function with a body, it excuses
> that function's recorded zero execution or absence from otherwise usable
> measurement, without excusing the file's threshold.
> The explanation must agree with the current source and any callers or
> configuration assumptions on which it relies. Only a current accepted
> independent assessment permits the exception. A file exception does not
> excuse unexecuted or not-measured functions in that file.
> The citation applies to its source item without conditional build matching
> and may remain when measured coverage satisfies the item's obligations.

Use an ordinary citation with a prose explanation. For a file threshold, attach
it to the root with Rust inner doc comments (`//!`); for a function, attach it to
that function. For example:

```rust
// :::{cite} habeas:coverage
// This defensive abort handles an invariant violation that public APIs
// cannot construct; the reviewed callers establish that invariant.
// :::
fn invariant_failure() { std::process::abort(); }
```

An inline citation can instead put its explanation in a Rust doc comment.
Only a current accepted independent citation review permits an exception.
A file exception does not excuse individual functions; a function exception
does not excuse its file's threshold or nested functions. A citation may remain
when coverage improves, and applies across build configurations without parsing
conditions in the explanation. The explanation and evidence belong in Git;
runtime profiles and reports do not. Exceptions never inflate coverage figures.
{impl}`requirements.test-coverage.check.exceptions.setup`
{cite}`requirements.test-coverage.check.exceptions.anchor`

### Citation reviews

Every source item outside the book that carries a `{cite}` reference, inline or fenced, other than a citation of `habeas:util`, needs a citation review. The item is the outline node its reference belongs to, or the whole file for a plain-text source. The review assesses whether each citation is sensible, meaning the item should be re-checked or kept in sync when the cited definition changes, and whether the procedure above calls for `{impl}` or `{test}` instead. A citation in a requirement or example declaration is reviewed as part of that definition's own assessment instead.

The review of an item at `src/lib.rs` with selector `impl[Thing]/fn[run]` is recorded at `evidence/citations/src/lib.rs/impl[Thing]%2Ffn[run].json`: the file's project-relative path, then the selector with every `/` and `%` percent-encoded, or `_root` for the root node. It has these fields:

| Field | Meaning |
| --- | --- |
| `file`, `item` | The item's project-relative path and outline selector. |
| `citations` | Its `{cite}` references in source order, each with `role`, `name`, and `commentary`, which is empty for an inline reference. |
| `determination`, `rationale` | The judgment and its Markdown explanation, with the same outcomes as other evidence. |
| `inputs` | The sources supporting it, including the item's outline node and each cited declaration. |

Validation reports a missing, false, or orphaned review, and a stale one: its item's hash changed, a cited declaration changed, or the citations or the words of their commentary changed. `habeas author --all` authors reviews that need attention, and `habeas author citations:<file>#<selector>` names one, such as `habeas author citations:src/lib.rs#fn[run]`; omit the selector for the root node.
{cite}`requirements.references.citation_review` {cite}`requirements.authoring.citation_prompt`

### Anchors

Some sources cannot or should not carry a reference themselves, such as a shipped agent skill. A requirement can anchor such a file with `:impl:` or `:test:` option lines immediately after its opening fence; an example can use `:test:`. Each anchor is an edge to the complete file, or with `path#selector` to one outline node in it, such as `src/lib.rs#fn[run]`. The requirement's evidence must contain an outline input selecting the anchored node or one of its ancestors (the empty selector selects the whole file), so changing it makes the evidence stale. Option lines are not part of the requirement text. Prefer a precise in-source reference whenever one is possible.
{cite}`requirements.references.anchors`

```text
:::{req} skill
:impl: skills/habeas/SKILL.md
The bundled skill MUST explain how to author evidence.
:::
```

### Rust items

For Rust, Habeas parses first-party source files, which are the `.rs` files among
the sources reference discovery considers, except under the project-root `vendor`
directory. A Rust source file that cannot be parsed is reported as an error.
Tests and Cargo examples need explicit connections to the book: a test function,
marked `#[test]` or another attribute whose path ends in `test`, needs a `{test}`
reference, and a Cargo example needs to `{cite}` a named example of the book.
Missing annotations on these items are validation errors.
{cite}`requirements.references.rust_item_coverage.parsing`
{cite}`requirements.references.coverage.tests`
{cite}`requirements.references.coverage.examples`

Other functions and types need no annotation or recorded assessment read merely
to account for their existence. Assessments still inspect relevant helpers, and
execution-coverage obligations continue to apply.
Place implementation references at meaningful roots; helpers reached from them
can remain unmarked. Recorded source reads still make an assessment stale when
those inputs change, but neither current reads nor older evidence versions
supply an item-coverage score or warnings.
{cite}`requirements.references.procedure`
{cite}`requirements.references.rust_item_coverage`
{cite}`requirements.ci.outline_inputs`

Rust selectors use syntactic ancestry within one repository-relative file, under the Rust outline profile below. Examples include `mod[local]/fn[run]`, `impl[Thing]/fn[run]`, `impl[Thing/Trait]/fn[run]`, `trait[Trait]/fn[read]`, `extern[C]/fn[puts]`, and `fn[outer]/fn[inner]`. An impl is named by its self type and optional trait as written, so `impl<T> Trait for Wrapper<T>` is `impl[Wrapper<T>/Trait]`. `use` declarations and item-position macro invocations are anonymous, such as `use@3f2a9c01b7de`. Modules are never resolved across files. {cite}`requirements.references.rust_item_selectors`

## Outlines

Habeas reads sources as outlines: trees of nodes chosen by a per-language profile from a pinned tree-sitter grammar. The file extension picks the profile; every other text file uses the plain-text profile. Each outline has a root node for the whole file. Grammar nodes a profile does not map are transparent, so their outline descendants appear under the nearest outline ancestor. Source in no mapped node, such as a top-level statement no profile maps or Markdown front matter, belongs to the root; profiles have no fallback kinds. Comments are never outline nodes. {cite}`requirements.references.outlines`

### Selectors

A selector is a `/`-separated path of segments from the root; the empty selector is the root. A named node's segment is `kind[name]`; an anonymous node's is `kind@hash`, the first twelve hex digits of its identity hash. Siblings whose segments would otherwise be identical gain `#1`, `#2`, and so on in source order, except `line` nodes: identical lines are interchangeable and a `line` selector resolves to any line with that content. In names, `%`, `[`, `]`, `/`, `#`, `@`, and whitespace are percent-encoded as UTF-8 bytes. A name made of parts, such as an impl's type and trait, joins the encoded parts with a literal `/` inside the brackets. Line numbers are never part of a selector. {cite}`requirements.references.outline_selectors`

### Hashes

A node's structural hash is the SHA-256 digest of a length-prefixed encoding of the kinds of its named grammar nodes, node boundaries, and, in source order, its text pieces, including siblings the profile attaches to it. A text piece is a leaf token's text or text inside a node that no child token covers, such as TOML string contents, YAML block scalars, or Markdown inline text. In every language, each text piece is hashed as its ordered list of whitespace-separated words, each encoded separately: whitespace is never hashed, so `"a  b"` and `"a b"` hash alike but `"ab"` differs, and reflowing prose does not change the hash. Comments the profile does not hash are excluded; for a hashed comment only its text and its comment group are hashed, without delimiters such as `//`, `///`, `//!`, `/*`, `*/`, or a leading `*`, so reflowing a doc comment across lines keeps the hash. Rust's groups are inner and outer doc comments, so moving words from an item's `///` comment into an adjacent `//!` comment changes the enclosing node's hash. A `line` node's hash uses the same word rule over the line's text. The identity hash is computed the same way but also skips the node's outline descendants, with their attached siblings, so editing a nested function does not change its parent's selector. {cite}`requirements.references.structural_hash`

### Comments

Each profile defines which grammar nodes are comments; in Markdown these are HTML comment blocks, so an inline HTML comment within a paragraph remains ordinary paragraph text. Comments on consecutive lines with no other source between them form one run. A comment that follows other source on the same line, including another comment, is a run by itself and belongs to the innermost node containing that line. Any other run belongs to the next outline node that starts after it within the smallest node containing it; when that container has no such node, the run belongs to the container, which is the root at the top level. A profile can bind a comment kind to its container instead, so its runs belong to the smallest node containing them: the Rust profile binds inner doc comments (`//!`, `/*!`), so a file-level inner doc comment belongs to the root. A node's line range runs from its earliest attached sibling or owned comment to its last line or owned comment. {cite}`requirements.references.outline_comments`

### Outline profiles

| Profile | Extensions | Kind | Grammar nodes | Name |
| --- | --- | --- | --- | --- |
| Rust | `.rs` | `fn` | `function_item`, `function_signature_item` | `name` |
| | | `struct`, `enum`, `union`, `trait`, `mod` | `struct_item`, `enum_item`, `union_item`, `trait_item`, `mod_item` | `name` |
| | | `impl` | `impl_item` | `type` field, then `/` and the `trait` field when present |
| | | `macro` | `macro_definition` | `name` |
| | | `macro` | `macro_invocation` in item position | anonymous |
| | | `const`, `static` | `const_item`, `static_item` | `name` |
| | | `type` | `type_item`, `associated_type` | `name` |
| | | `extern` | `foreign_mod_item` | ABI string, `Rust` when absent |
| | | `extern-crate` | `extern_crate_declaration` | `name` |
| | | `use` | `use_declaration` | anonymous |
| Python | `.py`, `.pyi` | `def` | `function_definition` | `name` |
| | | `class` | `class_definition` | `name` |
| TypeScript | `.ts`, `.mts`, `.cts`, `.tsx` | `function` | `function_declaration`, `generator_function_declaration`, `function_signature` | `name` |
| | | `class` | `class_declaration`, `abstract_class_declaration` | `name` |
| | | `method` | `method_definition`, `method_signature`, `abstract_method_signature` | `name` |
| | | `interface`, `type`, `enum` | `interface_declaration`, `type_alias_declaration`, `enum_declaration` | `name` |
| | | `namespace` | `internal_module`, `module` | `name` |
| CSS | `.css` | `rule` | `rule_set` | selector list, whitespace collapsed |
| | | `media`, `supports` | `media_statement`, `supports_statement` | query text, whitespace collapsed |
| | | `keyframes` | `keyframes_statement` | keyframes name |
| Markdown | `.md`, `.markdown` | `section` | `section` | heading text, whitespace collapsed; anonymous before the first heading |
| | | `paragraph` | `paragraph` | anonymous prose paragraph |
| | | `block` | `fenced_code_block` | anonymous literal code block; colon directives are recursive blocks |
| TOML | `.toml` | `table` | `table`, `table_array_element` | key as written |
| | | `pair` | `pair` | key as written |
| YAML | `.yml`, `.yaml` | `pair` | `block_mapping_pair`, `flow_pair` | `key` as written |
| | | `item` | `block_sequence_item` | anonymous |
| Plain text | any other | `line` | each non-blank line | anonymous |

Profile details:

- Rust: attributes and outer doc comments before an item attach to it. Doc comments, outer and inner, are hashed; other comments are not.
- Python: decorators attach to the decorated `def` or `class`. Docstrings are ordinary string statements and are hashed.
- TypeScript: `.tsx` files use the TSX grammar with the same table. An `export` wrapper is transparent.
- CSS: `/* */` comments are not hashed.
- Markdown: sections nest by heading level. An HTML comment block (`<!-- ... -->`) is a comment and is not hashed.
- TOML and YAML: `#` comments are not hashed. Quoted keys keep their quotes in names. In YAML, a comment before a key belongs to that key, even though the grammar places it at the end of the previous key's node; in TOML, a comment after a table's last pair stays in that table.

Grammar versions are pinned exactly in `Cargo.toml`. Upgrading a grammar or changing a profile can change selectors and hashes, so it is a deliberate change. {cite}`requirements.references.outlines`

## Moving code and requirements

Moving a function to another file or a requirement to another chapter changes
addresses that evidence records without changing what was reviewed. Make the
move with ordinary edits, then tell Habeas what moved:

```sh
habeas refactor --dry-run \
  --map 'src/config.rs#fn[load]=src/config/load.rs#fn[load]' \
  --map requirements.cli.check=requirements.core.check
```

A mapping names a file or directory, a `<file>#<selector>` node, or a definition
name, which also covers the names beneath it. For a definition name, Habeas
rewrites the `{impl}`, `{test}`, `{cite}`, `{fixme}`, and `{term}` references to
it; for a file or node, the `:impl:` and `:test:` anchors naming it. It then rewrites the evidence that read the moved items, but only where the
content is unchanged: the moved node's structural hash and the recorded
definition text must match once the mapping is undone. A record that fails any
check is left as it is and reported, and stays stale until `habeas author`
reassesses it. Rationales that name a moved item in backticks, as
`` `src/config.rs#fn[load]` `` or a full definition name, are updated too;
assessments are asked to cite locations that way rather than by line number.
Run without `--dry-run` to apply the changes. Moving and editing the same item
in one step leaves its evidence stale, so commit the move first.
{cite}`requirements.refactor.command` {cite}`requirements.refactor.mappings`
{cite}`requirements.refactor.reference_rewrite` {cite}`requirements.refactor.whole_record`
{cite}`requirements.refactor.rationale.addresses` {cite}`requirements.authoring.line_numbers.rejection`

## Checking and viewing

The test created by `habeas setup` calls `habeas::validate()`. Run `habeas coverage` to find missing evidence, false determinations, changed lines, changed reference sets, uncovered `{test}` references, misplaced or malformed `{fixme}` references, and missing or stale citation reviews. Validation accepts true and FIXME judgments when all other evidence checks pass. FIXME remains visible in status and the book with its recorded references and rationale. These checks are deterministic: they verify the saved evidence without inference or reassessing the reviewer's judgment about documented gaps. The check reports all the errors it finds, with diffs for changed text. Run `mdbook build` to render the book. {cite}`requirements.ci.determination`

Run `habeas status [<selection>]` from within the project for counts of false,
stale, and missing evidence files, plus commands for inspecting or reassessing
them. Combine `--false`, `--stale`, and `--missing` to list only those categories,
with one brief line per file. Stale lines name changed requirements, primary
implementation/test inputs, secondary assessment inputs, or other causes.

Without category filters, `--verbose` and `--all` show the detailed report.
That report includes validation findings and summarizes FIXME judgments by issue,
for example:

```text
- rust-lang/rust#123 — affects 22 judgments
- example/queue#45 — affects 3 judgments
- 16 judgments marked FIXME without an issue
```

Each judgment counts once per issue, even if it repeats that reference. A judgment
with several issues counts in each group; the final group counts judgments with
no issue reference. Only a FIXME string that is exactly `owner/repo#N` names an
issue, compared exactly; any other string, such as a gap description, a bare
`#N`, or an issue URL, counts as a gap without an issue. Groups with the most
affected judgments come first.
{cite}`requirements.cli.fixme_summary`

The detailed report also lists, in a "Disagreements" section, each selected
definition, citation review, and site review whose recorded rationale states
that its assessments disagreed under the `confirm` policy. The section includes both failed and accepted judgments. With a
selection, a citation review is listed when one of its citations names a
selected definition, and a site review when its requirement is selected.
{cite}`requirements.cli.status`

Use `--verbose` to list the actual judgments in each group, with their full names,
kinds, and recorded FIXME strings. `--all` shows every matching definition and its
evidence state. Stale or invalid FIXME evidence still reports its validation
findings. Use `habeas info <selection>` to print matching detail pages as Markdown,
including current texts, rationales, inputs, FIXME references, and findings. Both
commands take a definition selection: a full name selects exactly that definition,
and in a glob `*` can span any number of characters, including dots. {cite}`requirements.cli.status` {cite}`requirements.cli.info`
{cite}`requirements.references.definition_globs`

```sh
habeas info requirements.ci.outline_inputs
habeas info 'requirements.cli.*'
habeas status 'requirements.cli.*' --all
habeas status --verbose
```

Agent skills installed by Habeas point to `habeas info` for looking up definition details.

The build appends a Requirements index chapter automatically. To choose where the index goes, list a chapter in `SUMMARY.md` and put this directive in it:

```text
:::{requirements-index}
:::
```

The build fills the index chapter with a table of requirement and example states linking to their evidence pages. It adds an evidence page for every requirement and example as a subchapter of the index; each definition badge links to its definition anchor, with a separate integrated → link that opens the evidence page. The automatic chapter requires no source file or `SUMMARY.md` entry. `habeas setup` enables `output.html.fold` so these pages stay folded in the sidebar until a reader expands the index chapter. {cite}`requirements.index.chapter` {cite}`requirements.index.chapter.default` {cite}`requirements.index.detail_pages`

## Using a local checkout

To use a checkout instead of the registry package, install the CLI from that checkout and point setup at it:

```sh
cargo install --path /path/to/habeas-codicem
habeas setup --path /path/to/habeas-codicem
```

Run `habeas setup` in the consuming Cargo and mdBook project. Its book uses the installed `habeas mdbook` CLI; the repository-local `cargo habeas` alias is only for Habeas's own book.

## Named definitions

Use a definition for shared vocabulary. It has a stable chapter-qualified name,
a short display phrase, and an explanatory body:

```text
:::{definition} first_parent_history
:phrase: first-parent history

*First-parent history* is the sequence obtained by starting at a Git commit
and repeatedly following its first parent until reaching a root commit.
:::
```

In `md/glossary.md`, this declares `glossary.first_parent_history`.
Write `{term}` followed by that name in backticks to insert an ordinary link
whose text is “first-parent history”, without a badge. The phrase is plain text.
Definitions do not have their own evidence records or determinations.

Evidence includes each referenced definition as a separate input:

```json
{"definition":"glossary.first_parent_history","text":[":::{definition} first_parent_history",":phrase: first-parent history","","The sequence obtained by starting at a Git commit and repeatedly","following its first parent until reaching a root commit.",":::"]}
```

The authoring harness automatically captures definitions referenced by the
subject's requirement or example text and its reviewed inputs. It follows references between
definitions until no new definitions are found; cycles are allowed, and each
definition appears once. A requirements input's selection still selects only
requirements and examples. Their referenced definitions are captured regardless of name.

Changing a definition's phrase or body invalidates its snapshots. Validation reports missing or stale
snapshots without modifying them. A term link does not replace a function's required
requirement or example reference.

## Test execution coverage

{impl}`requirements.test-coverage.run`
{impl}`requirements.test-coverage.index`

`habeas coverage [-- <nextest arguments>]` runs instrumented Rust unit and
integration tests with nextest. With no arguments it selects the workspace.
It preserves nextest concurrency, filters, retries and test failures. Run
`cargo test --doc --workspace` separately for doctests.

Install `cargo-nextest` >= 0.9.116 and the active Rust toolchain's matching LLVM
tools (`rustup component add llvm-tools-preview`). `habeas setup` configures
`.config/nextest.toml` at the workspace root, preserving unrelated settings and
reporting wrapper conflicts. Both `habeas status` and the validation test check
this setup without running tests or requiring earlier coverage. Effective
profile inheritance and wrapper precedence are checked before each coverage run.

The requirements index automatically links to a generated **Documented coverage
gaps** subchapter. No coverage source chapter or directive is needed. Browse the
source annotations by directory and click a file to expand its explanations and
last recorded reviews. All proposals are included, even when a review is missing
or rejected, or measured coverage already passes. The book trusts these records;
`habeas status` and `habeas author` check annotations and reviews.

SQLite stores one current result per test within one instrumented build
configuration. An unfiltered workspace run clears the set, including removed
tests. A filtered run replaces every selected test before execution and preserves
unselected results and their original provenance. Selected tests that never
start remain pending and unavailable. Each retry replaces the previous attempt;
an incompatible build configuration clears the whole set.

`habeas coverage-check` reads this current set. Failed and interrupted attempts
remain visible and may have usable measurements; missing profiles cannot fall
back to earlier successes. Source and build-input changes invalidate combined
coverage. Coverage percentages count unique instrumented file-and-line
locations, including child processes; process percentages are not averaged.
Incomplete results make combined coverage unavailable.

The database, raw profiles, captured source and matching coverage maps live
under `habeas/coverage/` in Cargo's target directory and are disposable build
output. Current profiles and captured-source reports remain available until
their result is replaced; superseded artifacts are removed. Do not commit them.
`cargo clean` removes them. Legacy JSON results require recollection. Building
the book does not read these records, run tests, or collect profiles.

Instrumented compilation uses a separate cache under
`habeas/instrumented/` in that target directory, including when Cargo normally
uses a custom build directory. Test processes retain the caller's Cargo build
environment. When overriding the target directory for a run, use the same
`CARGO_TARGET_DIR` when checking saved coverage.

### Checking coverage after the suite

Run `habeas test` for the complete flow: collect instrumented coverage for the
whole workspace, then check the saved results. It fails if testing, collection,
or the coverage check fails, and never calls a model. In CI, the two steps can
be separate:

```sh
habeas coverage -- --workspace
habeas coverage-check
```

Run the second command only after the first succeeds. The standalone checker
never builds or executes tests. It requires at least 80% instrumented-line
coverage in each first-party Rust file and an accepted explanation for every
function with zero execution or no measurement, including feature- or
platform-excluded functions. A partly covered function needs no exception when
its file meets its target. The comparison uses exact counts, not rounded
percentages, averages across files, or an 80% target in each function.

The checker uses the book's combined latest-per-test selection in the active
configuration, including child processes. Missing, stale, corrupt, or old
line-only captures fail with guidance to recollect; citations cannot waive
measurement failures or restore superseded successes. Files proved to have no
executable obligations are reported separately. The output lists measured
coverage, unmet function obligations, and accepted exceptions separately.
Static `habeas::validate()` checks setup and saved assessment evidence without
requiring runtime coverage; it need not run last.
{impl}`requirements.test-coverage.check.guidance`
