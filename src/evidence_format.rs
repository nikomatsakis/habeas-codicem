//! Versioned SDK fields alongside Habeas's existing application fields.

pub(crate) mod criteria;

use crate::{
    judgment::Judgment,
    sdk::{HabeasDomain, HabeasEdgeLabel, HabeasNode, input_fingerprint},
};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
};
use trust_but_verify::graph::CriterionVersion;
use trust_but_verify::graph::Dependency;
use trust_but_verify::graph::Fingerprint;
use trust_but_verify::graph::Record;

const SDK_FIELDS: [&str; 3] = ["format_version", "review_version", "dependencies"];

// {cite}`habeas:util`
pub(crate) fn is_versioned(value: &Value) -> bool {
    SDK_FIELDS.iter().any(|field| value.get(*field).is_some())
}

// {cite}`habeas:util`
pub(crate) fn versioned_fields(
    value: &Value,
) -> io::Result<(
    Option<CriterionVersion>,
    Vec<Dependency<HabeasNode, HabeasEdgeLabel>>,
)> {
    if value["format_version"] == 3 && value.get("criterion_files").is_none() {
        return Err(io::Error::other("missing criterion files"));
    }
    if value["format_version"] == 2 && value.get("criteria").is_none() {
        return Err(io::Error::other(
            "requirement evidence format 2 requires both criteria",
        ));
    }
    if !matches!(value["format_version"].as_u64(), Some(1 | 2 | 3)) {
        return Err(io::Error::other(format!(
            "unsupported evidence format version {:?}",
            value["format_version"]
        )));
    }
    let version = value["review_version"]
        .as_str()
        .filter(|version| !version.is_empty())
        .ok_or_else(|| io::Error::other("versioned evidence requires a nonempty review_version"))?;
    let mut wire_dependencies: Value = value
        .get("dependencies")
        .cloned()
        .ok_or_else(|| io::Error::other("versioned evidence requires dependencies"))?;
    normalize_dependencies(&mut wire_dependencies)?;
    let dependencies = serde_json::from_value(wire_dependencies).map_err(io::Error::other)?;
    Ok((CriterionVersion::from_recorded(version), dependencies))
}

// {cite}`habeas:util`
fn normalize_dependencies(dependencies: &mut Value) -> io::Result<()> {
    let entries = dependencies
        .as_array_mut()
        .ok_or_else(|| io::Error::other("dependencies must be an array"))?;
    for entry in entries {
        if let Some(old) = entry
            .get("OutgoingEdges")
            .and_then(Value::as_array)
            .filter(|old| old.len() == 2)
        {
            let node: HabeasNode =
                serde_json::from_value(old[0].clone()).map_err(io::Error::other)?;
            let fingerprint: Fingerprint =
                serde_json::from_value(old[1].clone()).map_err(io::Error::other)?;
            let HabeasNode::Requirement(id) = node else {
                return Err(io::Error::other(
                    "historical outgoing dependency requires a requirement",
                ));
            };
            if fingerprint.scheme != "habeas-reference-set-v1" {
                return Err(io::Error::other("unknown historical outgoing fingerprint"));
            }
            *entry = serde_json::to_value(Dependency::<HabeasNode, HabeasEdgeLabel>::Node(
                HabeasNode::ReferenceSet(id),
                fingerprint,
            ))
            .map_err(io::Error::other)?;
        }
    }
    Ok(())
}

/// Read-only semantic view used by the existing application checks.
pub(crate) fn view(value: &Value) -> io::Result<Value> {
    if is_versioned(value) {
        versioned_fields(value)?;
    }
    application_fields(value)
}

/// Extract application fields independently of the SDK header and dependencies.
pub(crate) fn application_fields(value: &Value) -> io::Result<Value> {
    if !is_versioned(value) {
        return Ok(value.clone());
    }
    let mut object = value
        .as_object()
        .cloned()
        .ok_or_else(|| io::Error::other("expected an evidence object"))?;
    for field in SDK_FIELDS {
        object.remove(field);
    }
    object.remove("review_context");
    if let Some(criteria) = object.remove("criteria") {
        let (judgment, _) =
            crate::authoring::corrections::combine_criteria(&criteria)?.evidence()?;
        if !object.contains_key("requirement")
            || !object.contains_key("references")
            || object.get("determination") != Some(&judgment.to_value())
        {
            return Err(io::Error::other(
                "requirement judgment does not match its criteria",
            ));
        }
    }
    if let Some(corrections) = object.remove("corrections") {
        if object.get("determination") != Some(&Value::Bool(false))
            || !object.contains_key("references")
        {
            return Err(io::Error::other(
                "corrections require a failed definition assessment",
            ));
        }
        crate::authoring::corrections::AssessmentResult::Failed {
            corrections: serde_json::from_value(corrections)?,
        }
        .evidence()?;
    }
    Ok(Value::Object(object))
}

// {impl}`requirements.sdk.habeas.evidence_format`
pub(crate) fn decode(
    value: &Value,
    subject: &HabeasNode,
) -> io::Result<Record<HabeasNode, HabeasEdgeLabel>> {
    let mut metadata = view(value)?;
    check_shape(&metadata, subject)?;
    Judgment::from_value(&metadata["determination"]).map_err(io::Error::other)?;
    metadata["rationale"]
        .as_str()
        .filter(|rationale| !rationale.trim().is_empty())
        .ok_or_else(|| io::Error::other("evidence rationale must be nonempty"))?;
    let (version, dependencies) = if is_versioned(value) {
        versioned_fields(value)?
    } else {
        let inputs = metadata["inputs"]
            .as_array()
            .ok_or_else(|| io::Error::other("evidence inputs must be an array"))?;
        let mut dependencies = Vec::new();
        for input in inputs {
            let selector = crate::inputs::InputSelector::from_input(input)
                .ok_or_else(|| io::Error::other("invalid historical evidence input"))?;
            dependencies.push(Dependency::Node(
                HabeasNode::from(&selector),
                input_fingerprint(input),
            ));
        }
        if matches!(subject, HabeasNode::Requirement(_)) {
            let digest = metadata["references"]
                .as_str()
                .ok_or_else(|| io::Error::other("evidence requires references"))?;
            dependencies.push(Dependency::Node(
                match subject {
                    HabeasNode::Requirement(id) => HabeasNode::ReferenceSet(id.clone()),
                    _ => unreachable!(),
                },
                Fingerprint::new("habeas-reference-set-v1".into(), digest.into()),
            ));
        }
        (None, dependencies)
    };
    if is_versioned(value)
        && let Some(context) = value.get("review_context")
    {
        metadata["review_context"] = context.clone();
    }
    if let Some(criteria) = value.get("criteria") {
        metadata["criteria"] = criteria.clone();
    }
    if let Some(items) = value.get("corrections") {
        metadata["corrections"] = items.clone();
    }
    Ok(Record::new(version, dependencies, metadata))
}

// {impl}`requirements.definitions.inputs`
/// Validate stored forms without consulting current sources or review policy.
fn check_shape(value: &Value, subject: &HabeasNode) -> io::Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| io::Error::other("evidence must be an object"))?;
    let fields: &[&str] = match subject {
        HabeasNode::Requirement(_) if object.contains_key("example") => &[
            "example",
            "determination",
            "rationale",
            "references",
            "inputs",
        ],
        HabeasNode::Requirement(_) => &[
            "requirement",
            "determination",
            "rationale",
            "references",
            "inputs",
        ],
        HabeasNode::Source(_) => &[
            "file",
            "item",
            "citations",
            "determination",
            "rationale",
            "inputs",
        ],
        HabeasNode::SiteReview { .. } => &[
            "requirement",
            "file",
            "item",
            "queries",
            "applies",
            "fixmes",
            "determination",
            "rationale",
            "inputs",
        ],
        _ => return Err(io::Error::other("not a Habeas review identity")),
    };
    if object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)) {
        return Err(io::Error::other(
            "evidence fields do not match the review kind",
        ));
    }
    for field in fields.iter().filter(|field| {
        !matches!(
            **field,
            "determination" | "inputs" | "citations" | "queries" | "fixmes" | "applies"
        )
    }) {
        if !value[*field].is_string() {
            return Err(io::Error::other(format!(
                "evidence {field} must be a string"
            )));
        }
    }
    for field in ["inputs", "citations", "queries", "fixmes"] {
        if object.contains_key(field) && !value[field].is_array() {
            return Err(io::Error::other(format!(
                "evidence {field} must be an array"
            )));
        }
    }
    if object.contains_key("applies") && !value["applies"].is_boolean() {
        return Err(io::Error::other("evidence applies must be a boolean"));
    }
    for input in value["inputs"].as_array().expect("checked inputs") {
        let object = input
            .as_object()
            .ok_or_else(|| io::Error::other("evidence input must be an object"))?;
        let selector = crate::inputs::InputSelector::from_input(input)
            .ok_or_else(|| io::Error::other("invalid historical evidence input"))?;
        let valid = match selector {
            crate::inputs::InputSelector::Outline { .. } => {
                object.len() == 3
                    && input["file"].is_string()
                    && input["item"].is_string()
                    && input["hash"].as_str().is_some_and(hex_digest)
            }
            crate::inputs::InputSelector::Definition { .. } => {
                object.len() == 2 && input["definition"].is_string() && string_array(&input["text"])
            }
            crate::inputs::InputSelector::Requirements { .. } => {
                object.len() == 3
                    && input["requirements"].is_string()
                    && string_array(&input["matches"])
                    && string_array(&input["text"])
            }
        };
        if !valid {
            return Err(io::Error::other("malformed historical evidence input"));
        }
    }
    if object.contains_key("references") && !value["references"].as_str().is_some_and(hex_digest) {
        return Err(io::Error::other(
            "evidence references must be a lowercase hexadecimal SHA-256 digest",
        ));
    }
    Ok(())
}

// {cite}`habeas:util`
fn string_array(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|values| values.iter().all(Value::is_string))
}
// {cite}`habeas:util`
fn hex_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// {impl}`requirements.sdk.habeas.evidence_format`
pub(crate) fn encode(record: &Record<HabeasNode, HabeasEdgeLabel>) -> io::Result<Value> {
    let mut value = record.output.clone();
    let object = value
        .as_object_mut()
        .ok_or_else(|| io::Error::other("Habeas review output must be an object"))?;
    Judgment::from_value(object.get("determination").unwrap_or(&Value::Null))
        .map_err(io::Error::other)?;
    object
        .get("rationale")
        .and_then(Value::as_str)
        .filter(|rationale| !rationale.trim().is_empty())
        .ok_or_else(|| io::Error::other("evidence rationale must be nonempty"))?;
    object.insert(
        "format_version".into(),
        json!(if object.contains_key("criteria") {
            2
        } else {
            1
        }),
    );
    object.insert(
        "review_version".into(),
        json!(
            record
                .version
                .as_ref()
                .map_or("*", CriterionVersion::as_str)
        ),
    );
    object.insert(
        "dependencies".into(),
        serde_json::to_value(&record.dependencies).map_err(io::Error::other)?,
    );
    Ok(value)
}

/// Publish the accepted subject only after its criterion records are available.
pub(crate) fn publish(path: &Path, value: Value) -> io::Result<()> {
    let _guard = criteria::publication_lock(path, &value)?;
    publish_locked(path, value)
}

fn publish_locked(path: &Path, value: Value) -> io::Result<()> {
    let subject = criteria::subject_file(value.clone())?;
    criteria::save_members(path, &value)?;
    write_atomic(path, &subject)
}

// {impl}`requirements.sdk.habeas.evidence_conversion.atomic`
pub(crate) fn write_atomic(path: &Path, value: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("evidence path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    if let Err(error) = file.write_all(&bytes) {
        file.close()?;
        return Err(error);
    }
    match file.persist(path) {
        Ok(_) => Ok(()),
        Err(error) => {
            error.file.close()?;
            Err(error.error)
        }
    }
}

/// Called only for application-validated current legacy records in a write path.
pub(crate) fn convert_file(path: &Path, subject: &HabeasNode) -> io::Result<()> {
    let bytes = std::fs::read(path)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if is_versioned(&value) {
        // Validate an existing version before declaring conversion unnecessary.
        decode(&criteria::expand(path, value)?, subject)?;
        return Ok(());
    }
    write_atomic(path, &encode(&decode(&value, subject)?)?)
}

/// Application checks still report their detailed field-specific failures.
pub(crate) fn check_native(
    value: &Value,
    subject: &HabeasNode,
    domain: &HabeasDomain,
    label: &str,
    errors: &mut Vec<String>,
) {
    if !is_versioned(value) {
        return;
    }
    if let Some(criteria) = value.get("criteria").and_then(Value::as_object) {
        for (name, record) in criteria {
            if let Some(revision) = record["revision"].as_str()
                && !crate::sdk::review_version()
                    .is_compatible_with(CriterionVersion::from_recorded(revision).as_ref())
            {
                errors.push(format!("{label}: {name} review version changed"));
            }
        }
    }
    // The application validators report application fields individually.
    // Freshness needs only the SDK header, not a second strict application decode.
    let record = versioned_fields(value)
        .map(|(version, dependencies)| Record::new(version, dependencies, value.clone()));
    match record.and_then(|mut record| {
            let reference_set_changed = match subject {
                HabeasNode::Requirement(id)
                    if record.dependencies.iter().any(|dependency| {
                        matches!(dependency, Dependency::OutgoingEdges(node, HabeasEdgeLabel::Mandatory, _) if node == subject)
                    }) =>
                {
                    record.output["references"]
                        .as_str()
                        .is_some_and(|references| {
                            domain.reference_set(id).is_ok_and(|current| current != references)
                        })
                }
                _ => false,
            };
            // Existing application checks give precise diagnostics for these
            // same historical observations. Keep generic findings for versions
            // and additional SDK observations that those checks cannot explain.
            record.dependencies.retain(|dependency| match dependency {
                Dependency::Node(HabeasNode::ReferenceSet(id), fingerprint)
                    if matches!(subject, HabeasNode::Requirement(subject_id) if subject_id == id)
                        && fingerprint.scheme == "habeas-reference-set-v1" =>
                {
                    record.output["references"].as_str() != Some(&fingerprint.value)
                }
                // Only status and authoring may refresh remote issue snapshots.
                Dependency::Node(HabeasNode::GithubIssue(_), _) => false,
                Dependency::Node(node, fingerprint) => {
                    let Ok(selector) = node.selector() else { return true };
                    if record.output["inputs"].as_array().into_iter().flatten().any(|input| {
                        crate::inputs::InputSelector::from_input(input).as_ref() == Some(&selector)
                            && input_fingerprint(input) == *fingerprint
                    }) { return false; }
                    // Historical source reads hashed the full evidence input. Compare those
                    // digests using their original representation, even without a matching input field.
                    if matches!(node, HabeasNode::Source(_)) && fingerprint.scheme == "habeas-input-v1" {
                        return !selector.resolve(&domain.root, &domain.definitions, &domain.outlines)
                            .is_ok_and(|resolved| input_fingerprint(&selector.to_input(&resolved)) == *fingerprint);
                    }
                    true
                }
                Dependency::OutgoingEdges(node, _label, fingerprint) => {
                    !(node == subject
                        && matches!(subject, HabeasNode::Requirement(_))
                        && ((_label == &HabeasEdgeLabel::Mandatory && reference_set_changed)
                            || (fingerprint.scheme == "habeas-reference-set-v1"
                                && record.output["references"].as_str()
                                    == Some(&fingerprint.value))))
                }
            });
            record.is_current(domain, &crate::sdk::review_version())
    }) {
        Ok(true) => {}
        Ok(false) => errors.push(format!("{label}: review version or SDK dependency changed")),
        Err(error) => errors.push(format!("{label}: cannot check SDK evidence: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{authoring::AuthoringSubject, inputs::OutlineCache};
    use std::collections::BTreeMap;
    use std::fs;
    use trust_but_verify::domain::Domain;

    fn legacy(subject: &AuthoringSubject) -> Value {
        let base = json!({"determination":{"FIXME":["example/project#7"]},
            "rationale":"Historical rationale.", "inputs":[
                {"file":"deleted.rs","item":"fn[old]","hash":"a".repeat(64)},
                {"requirements":"old.ready","matches":["old.ready"],"text":["Historical text."]}]});
        let mut value = base;
        match subject {
            AuthoringSubject::Definition(_) => {
                value["requirement"] = json!("Historical text.");
                value["references"] = json!("b".repeat(64));
            }
            AuthoringSubject::Citation { file, item } => {
                value["file"] = json!(file);
                value["item"] = json!(item);
                value["citations"] = json!([{"role":"cite","name":"old.ready","commentary":"Historical commentary."}]);
            }
            AuthoringSubject::Site {
                requirement,
                file,
                item,
            } => {
                value["requirement"] = json!(requirement);
                value["file"] = json!(file);
                value["item"] = json!(item);
                value["queries"] = json!(["kind: function_item"]);
                value["applies"] = json!(true);
                value["fixmes"] = json!([]);
            }
        }
        value
    }

    // {test}`requirements.authoring.persistence.corrections`
    // {test}`requirements.sdk.habeas.evidence_format`
    #[test]
    fn failed_definition_corrections_round_trip_and_validate_without_source_access() {
        let subject = AuthoringSubject::Definition("old.ready".into());
        let node = HabeasNode::review_subject(&subject);
        let mut old = legacy(&subject);
        old["determination"] = json!(false);
        let mut native = encode(&decode(&old, &node).unwrap()).unwrap();
        let change = json!({"kind":"manual","instruction":"Assert the page ID.","rationale":"The test checks only presence."});
        native["corrections"] = json!([change]);
        assert_eq!(encode(&decode(&native, &node).unwrap()).unwrap(), native);
        assert_eq!(view(&native).unwrap(), old);
        for invalid in [
            json!([]),
            json!([{"kind":"manual","instruction":"fix","rationale":" "}]),
            json!([{"kind":"add_reference","role":"cite","file":"a","selector":"","rationale":"x"}]),
        ] {
            native["corrections"] = invalid;
            assert!(decode(&native, &node).is_err());
        }
    }

    // {test}`requirements.sdk.habeas.evidence_format`
    #[tokio::test]
    async fn loading_and_inspecting_a_reference_correction_preserve_the_source_and_record() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir(root.join("md")).unwrap();
        std::fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
        std::fs::write(
            root.join("md/rules.md"),
            ":::{req} ready\nReady MUST work.\n:::\n",
        )
        .unwrap();
        let target = root.join("check.rs");
        let original_source = "#[test]\nfn checks_ready() {}\n";
        std::fs::write(&target, original_source).unwrap();
        let subject = AuthoringSubject::Definition("rules.ready".into());
        let node = HabeasNode::review_subject(&subject);
        let corrections = json!([{"kind":"add_reference", "role":"test", "file":"check.rs", "selector":"fn[checks_ready]", "rationale":"This test exercises ready."}]);
        let mut previous = legacy(&subject);
        previous["determination"] = json!(false);
        let mut value = encode(&decode(&previous, &node).unwrap()).unwrap();
        value["corrections"] = corrections.clone();
        let evidence_path = subject.evidence_path(root);
        write_atomic(&evidence_path, &value).unwrap();
        let original_evidence = std::fs::read(&evidence_path).unwrap();
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        assert_eq!(inspection.report.evidence_files, 1);
        let graph = HabeasDomain::new(root, &inspection.definitions, &inspection.outlines);
        let record = graph
            .load_evidence(
                &graph.cache().intern_node(node),
                &crate::sdk::review_criterion(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.output["corrections"], corrections);
        assert_eq!(encode(&record).unwrap(), value);
        assert_eq!(std::fs::read(&target).unwrap(), original_source.as_bytes());
        assert_eq!(std::fs::read(evidence_path).unwrap(), original_evidence);
    }

    // {test}`requirements.sdk.habeas.evidence_format`
    // {test}`requirements.sdk.habeas.evidence_conversion`
    // {test}`requirements.sdk.habeas.evidence_conversion.provenance`
    // {test}`requirements.sdk.habeas.evidence_conversion.legacy_freshness`
    #[test]
    fn legacy_conversion_preserves_every_historical_field_without_resolving_sources() {
        let subjects = [
            (
                "requirement",
                AuthoringSubject::Definition("old.ready".into()),
            ),
            ("example", AuthoringSubject::Definition("old.sample".into())),
            (
                "citation",
                AuthoringSubject::Citation {
                    file: "deleted.rs".into(),
                    item: "fn[old]".into(),
                },
            ),
            (
                "site",
                AuthoringSubject::Site {
                    requirement: "old.ready".into(),
                    file: "deleted.rs".into(),
                    item: "fn[old]".into(),
                },
            ),
        ];
        for (kind, subject) in subjects {
            let mut old = legacy(&subject);
            if kind == "example" {
                let text = old.as_object_mut().unwrap().remove("requirement").unwrap();
                old["example"] = text;
            }
            let node = HabeasNode::review_subject(&subject);
            // Unversioned legacy records predate criterion and precedent metadata.
            // Such fields require a versioned format rather than silently extending legacy data.
            for field in ["review_context", "criteria", "corrections"] {
                let mut unsupported = old.clone();
                unsupported[field] = json!({"historical":"value"});
                assert!(
                    decode(&unsupported, &node).is_err(),
                    "legacy accepted {field}"
                );
            }
            let record = decode(&old, &node).unwrap();
            assert_eq!(record.version, None);
            assert_eq!(record.output, old);
            assert_eq!(record.output["rationale"], "Historical rationale.");
            assert_eq!(
                record.dependencies[0],
                Dependency::Node(
                    HabeasNode::from(
                        &crate::inputs::InputSelector::from_input(&old["inputs"][0]).unwrap()
                    ),
                    input_fingerprint(&old["inputs"][0])
                )
            );
            assert_eq!(
                record.dependencies.len(),
                if matches!(subject, AuthoringSubject::Definition(_)) {
                    3
                } else {
                    2
                }
            );
            let native = encode(&record).unwrap();
            assert_eq!(native["format_version"], 1);
            assert_eq!(native["review_version"], "*");
            assert_eq!(view(&native).unwrap(), old);
            assert_eq!(
                decode(&native, &node).unwrap().dependencies,
                record.dependencies
            );
            assert!(!native.to_string().contains("source text"));
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join(format!("{kind}.json"));
            fs::write(&path, old.to_string()).unwrap();
            convert_file(&path, &node).unwrap();
            let converted: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(converted, native);
            assert_eq!(view(&converted).unwrap(), old);
        }
    }

    // {test}`requirements.sdk.habeas.evidence_conversion`
    #[test]
    fn legacy_true_false_and_fixme_determinations_preserve_the_application_answer() {
        let subject = AuthoringSubject::Definition("old.ready".into());
        let node = HabeasNode::review_subject(&subject);
        for determination in [
            json!(true),
            json!(false),
            json!({"FIXME": ["example/repo#1"]}),
        ] {
            let mut old = legacy(&subject);
            old["determination"] = determination;
            let record = decode(&old, &node).unwrap();
            assert_eq!(record.output, old);
            assert!(record.output.get("result").is_none());
            assert!(record.output.get("metadata").is_none());
            let native = encode(&record).unwrap();
            assert_eq!(view(&native).unwrap(), old);
            assert_eq!(decode(&native, &node).unwrap().output, record.output);
        }
    }

    // {test}`requirements.sdk.habeas.evidence_format.errors`
    #[test]
    fn partial_headers_and_invalid_records_never_fall_back_to_legacy() {
        let subject = AuthoringSubject::Definition("old.ready".into());
        let node = HabeasNode::review_subject(&subject);
        for header in [
            json!({"format_version":2}),
            json!({"review_version":"v1"}),
            json!({"dependencies":[]}),
            json!({"format_version":1,"review_version":"","dependencies":[]}),
            json!({"format_version":1,"review_version":"v1","dependencies":[{"bad":true}]}),
        ] {
            let mut value = legacy(&subject);
            value
                .as_object_mut()
                .unwrap()
                .extend(header.as_object().unwrap().clone());
            assert!(view(&value).is_err());
            assert!(decode(&value, &node).is_err());
        }
        let mut value = legacy(&subject);
        value["determination"] = json!("bad");
        assert!(decode(&value, &node).is_err());
        for field in ["requirement", "references", "inputs"] {
            let mut malformed = legacy(&subject);
            malformed.as_object_mut().unwrap().remove(field);
            assert!(decode(&malformed, &node).is_err());
        }
        let mut malformed = legacy(&subject);
        malformed["inputs"][0]["hash"] = json!("not a digest");
        assert!(decode(&malformed, &node).is_err());
        let record = decode(&legacy(&subject), &node).unwrap();
        for invalid in [
            json!(null),
            json!([]),
            json!({"determination": "bad", "rationale": "A review."}),
            json!({"rationale": "A review."}),
            json!({"determination": true}),
            json!({"determination": true, "rationale": 7}),
            json!({"determination": true, "rationale": "   "}),
        ] {
            let mut malformed = record.clone();
            malformed.output = invalid;
            assert!(encode(&malformed).is_err());
        }
    }

    // {test}`requirements.ci.schema`
    // {test}`requirements.sdk.habeas.evidence_format`
    // {test}`requirements.sdk.habeas.evidence_format.errors`
    #[test]
    fn native_and_legacy_records_reject_the_same_malformed_application_fields() {
        let subject = AuthoringSubject::Definition("old.ready".into());
        let node = HabeasNode::review_subject(&subject);
        let old = legacy(&subject);
        let native = encode(&decode(&old, &node).unwrap()).unwrap();
        for valid in [old, native] {
            assert!(decode(&valid, &node).is_ok());
            for (pointer, change) in [
                ("/inputs/0/hash", json!("not a digest")),
                (
                    "/inputs/0",
                    json!({"file":"old.rs","item":"fn[old]","hash":"a".repeat(64),"text":["source bytes"]}),
                ),
                ("/rationale", json!("")),
                ("/rationale", json!(" \t")),
                ("/requirement", json!(17)),
                ("/references", json!("not a digest")),
            ] {
                let mut invalid = valid.clone();
                *invalid.pointer_mut(pointer).unwrap() = change;
                assert!(decode(&invalid, &node).is_err(), "accepted {invalid}");
            }
            let mut invalid = valid.clone();
            invalid.as_object_mut().unwrap().remove("requirement");
            assert!(decode(&invalid, &node).is_err(), "accepted {invalid}");

            let mut corrections = valid;
            corrections["corrections"] = json!([{"kind":"manual","instruction":"Add the check.","rationale":"The boundary is untested."}]);
            corrections["determination"] = json!(true);
            assert!(
                decode(&corrections, &node).is_err(),
                "accepted {corrections}"
            );
            corrections["determination"] = json!(false);
            corrections.as_object_mut().unwrap().remove("references");
            assert!(
                decode(&corrections, &node).is_err(),
                "accepted {corrections}"
            );
        }
    }

    // {test}`requirements.sdk.habeas.evidence_conversion`
    // {test}`requirements.sdk.habeas.evidence_conversion.atomic`
    // {test}`requirements.sdk.habeas.evidence_conversion.idempotent`
    // {test}`requirements.sdk.habeas.evidence_conversion.writes`
    // {test}`requirements.sdk.habeas.evidence_format.loading`
    #[tokio::test]
    async fn loading_is_read_only_and_conversion_is_in_place_idempotent_and_preserves_failures() {
        let root = tempfile::tempdir().unwrap();
        let subject = AuthoringSubject::Definition("old.ready".into());
        let node = HabeasNode::review_subject(&subject);
        let path = subject.evidence_path(root.path());
        write_atomic(&path, &legacy(&subject)).unwrap();
        let before = std::fs::read(&path).unwrap();
        let definitions = BTreeMap::new();
        let outlines = OutlineCache::default();
        let graph = HabeasDomain::new(root.path(), &definitions, &outlines);
        let record = graph
            .load_evidence(
                &graph.cache().intern_node(node.clone()),
                &crate::sdk::review_criterion(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.version, None);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        convert_file(&path, &node).unwrap();
        let after = std::fs::read(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_ne!(after, before);
        convert_file(&path, &node).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), after);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        std::fs::write(&path, b"malformed").unwrap();
        assert!(convert_file(&path, &node).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"malformed");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        let missing = HabeasNode::Requirement(crate::sdk::RequirementId("missing".into()));
        assert!(
            graph
                .load_evidence(
                    &graph.cache().intern_node(missing.clone()),
                    &crate::sdk::review_criterion()
                )
                .await
                .unwrap()
                .is_none()
        );
        assert!(!missing.evidence_path(root.path()).unwrap().exists());
    }

    // {test}`requirements.sdk.habeas.evidence_conversion.legacy_freshness`
    // {test}`requirements.sdk.habeas.evidence_format`
    #[test]
    fn native_freshness_checks_versions_inputs_and_application_fields() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("md")).unwrap();
        std::fs::write(root.path().join("book.toml"), "[book]\nsrc='md'\n").unwrap();
        std::fs::write(
            root.path().join("md/rules.md"),
            ":::{req} ready\nReady MUST work.\n:::\n",
        )
        .unwrap();
        let definitions = crate::evidence::load_definitions(root.path()).unwrap();
        let outlines = OutlineCache::default();
        let graph = HabeasDomain::new(root.path(), &definitions, &outlines);
        let node = HabeasNode::Requirement(crate::sdk::RequirementId("rules.ready".into()));
        let selector = node.selector().unwrap();
        let input = selector.to_input(
            &selector
                .resolve(root.path(), &definitions, &outlines)
                .unwrap(),
        );
        let metadata = json!({"requirement":"Ready MUST work.","references":"b".repeat(64),
            "determination":false,"rationale":"Still negative.","inputs":[input]});
        let mut record = decode(&metadata, &node).unwrap();
        // Isolate input/version comparison; reference checks remain application policy.
        record
            .dependencies
            .retain(|dependency| matches!(dependency, Dependency::Node(node, _) if !matches!(node, HabeasNode::ReferenceSet(_))));
        assert!(
            record
                .is_current(&graph, &CriterionVersion::new("future-review-version"))
                .unwrap()
        );
        record.version = Some(CriterionVersion::new("old-concrete-version"));
        assert!(
            !record
                .is_current(&graph, &crate::sdk::review_version())
                .unwrap()
        );
        record.version = None;
        std::fs::write(
            root.path().join("md/rules.md"),
            ":::{req} ready\nChanged MUST work.\n:::\n",
        )
        .unwrap();
        let changed_definitions = crate::evidence::load_definitions(root.path()).unwrap();
        let changed = HabeasDomain::new(&graph.root, &changed_definitions, &graph.outlines);
        assert!(
            !record
                .is_current(&changed, &CriterionVersion::new("any"))
                .unwrap()
        );
    }
    // {test}`requirements.sdk.habeas.evidence_conversion`
    // {test}`requirements.sdk.habeas.evidence_conversion.atomic`
    #[test]
    fn atomic_conversion_replaces_the_file_and_never_exposes_partial_bytes() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicBool, Ordering},
        };
        let root = tempfile::tempdir().unwrap();
        let subject = AuthoringSubject::Definition("old.ready".into());
        let node = HabeasNode::review_subject(&subject);
        let path = subject.evidence_path(root.path());
        let old = legacy(&subject);
        write_atomic(&path, &old).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut after =
            serde_json::to_vec_pretty(&encode(&decode(&old, &node).unwrap()).unwrap()).unwrap();
        after.push(b'\n');
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&path).unwrap().ino()
        };
        let barrier = Arc::new(Barrier::new(2));
        let done = Arc::new(AtomicBool::new(false));
        std::thread::scope(|scope| {
            let writer_barrier = barrier.clone();
            let writer_done = done.clone();
            let path = &path;
            scope.spawn(move || {
                writer_barrier.wait();
                convert_file(path, &node).unwrap();
                writer_done.store(true, Ordering::SeqCst);
            });
            barrier.wait();
            loop {
                let bytes = std::fs::read(&path).unwrap();
                assert!(bytes == before || bytes == after);
                if done.load(Ordering::SeqCst) {
                    break;
                }
            }
        });
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_ne!(std::fs::metadata(&path).unwrap().ino(), inode);
        }
        assert_eq!(std::fs::read(&path).unwrap(), after);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), b"original").unwrap();
        assert!(write_atomic(&path, &old).is_err());
        assert_eq!(std::fs::read(path.join("keep")).unwrap(), b"original");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }
}
