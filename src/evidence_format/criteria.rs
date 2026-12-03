//! The subject file selects immutable criterion records. Replacing it publishes a
//! complete assessment, including the confirmation policy's subject-level fields.
use super::{decode, encode, hex_digest, write_atomic};
use crate::authoring::corrections::{AssessmentResult, combine_criteria};
use crate::sdk::{HabeasDomain, HabeasEdgeLabel, HabeasNode, RequirementId};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use trust_but_verify::domain::{Domain, NodeContents};
use trust_but_verify::graph::{Dependency, Record};

pub(crate) const NAMES: [&str; 2] = ["structural", "behavioral"];
type Review = Record<HabeasNode, HabeasEdgeLabel>;

fn directory(path: &Path) -> PathBuf {
    path.parent()
        .unwrap()
        .join("criteria")
        .join(path.file_stem().unwrap())
}

fn digest(value: &Value) -> io::Result<String> {
    Ok(Sha256::digest(serde_json::to_vec(value)?)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn load(path: &Path, name: &str, hash: &Value) -> io::Result<Value> {
    let hash = hash
        .as_str()
        .filter(|s| hex_digest(s))
        .ok_or_else(|| io::Error::other("invalid criterion record digest"))?;
    let file = directory(path).join(name).join(format!("{hash}.json"));
    let value = serde_json::from_slice(
        &fs::read(&file)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))?,
    )?;
    if digest(&value)? != hash {
        return Err(io::Error::other(format!(
            "{name} criterion record digest changed"
        )));
    }
    Ok(value)
}

/// A reader that raced publication may have read the old subject just before
/// its superseded files were removed. Retry only when the subject changed.
fn read_snapshot<T>(
    path: &Path,
    mut subject: Value,
    read: impl Fn(&Value) -> io::Result<T>,
) -> io::Result<T> {
    loop {
        match read(&subject) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let current: Value = serde_json::from_slice(&fs::read(path)?)?;
                if current == subject {
                    return Err(error);
                }
                subject = current;
            }
            result => return result,
        }
    }
}

/// A partial pair can accompany a historical overall review, or stand alone
/// until the second result is accepted. Neither case fabricates a verdict.
pub(crate) fn files(subject: &Value) -> io::Result<Option<&Map<String, Value>>> {
    if subject.get("criterion_files").is_none() && subject["format_version"] != 3 {
        return Ok(None);
    }
    let files = subject["criterion_files"]
        .as_object()
        .ok_or_else(|| io::Error::other("missing criterion files"))?;
    let count = match (
        subject["format_version"].as_u64(),
        subject.get("determination"),
    ) {
        (Some(1), Some(_)) | (Some(3), None) => 1,
        (Some(3), Some(_)) => 2,
        _ => return Err(io::Error::other("invalid criterion file format")),
    };
    if files.len() != count
        || files.iter().any(|(name, hash)| {
            !NAMES.contains(&name.as_str()) || !hash.as_str().is_some_and(hex_digest)
        })
    {
        return Err(io::Error::other("invalid criterion file references"));
    }
    Ok(Some(files))
}

fn criterion_value(path: &Path, subject: &Value, name: &str) -> io::Result<Option<Value>> {
    if let Some(hash) = files(subject)?.and_then(|files| files.get(name)) {
        load(path, name, hash).map(Some)
    } else {
        Ok(subject["criteria"].get(name).cloned())
    }
}

pub(crate) fn criterion(path: &Path, subject: Value, name: &str) -> io::Result<Option<Review>> {
    read_snapshot(path, subject, |subject| {
        criterion_value(path, subject, name)?
            .map(serde_json::from_value)
            .transpose()
            .map_err(io::Error::other)
    })
}

/// Authoring can use an accepted independent criterion before its sibling exists.
pub(crate) fn review_history(path: &Path, value: Value, node: &HabeasNode) -> io::Result<Review> {
    read_snapshot(path, value, |subject| {
        let Some(members) = files(subject)?.filter(|members| members.len() == 1) else {
            return decode(&expand(path, subject.clone())?, node);
        };
        let mut history = if subject.get("determination").is_some() {
            decode(&expand(path, subject.clone())?, node)?
        } else {
            Record::new(None, Vec::new(), json!({}))
        };
        for (name, hash) in members {
            let member = load(path, name, hash)?;
            let record: Review = serde_json::from_value(member.clone())?;
            serde_json::from_value::<AssessmentResult>(record.output)?.evidence()?;
            history.output["criteria"][name] = member;
        }
        Ok(history)
    })
}

/// Restore the portable subject representation consumed by validators and stdout.
pub(crate) fn expand(path: &Path, value: Value) -> io::Result<Value> {
    if files(&value)?.is_none() {
        return Ok(value);
    }
    read_snapshot(path, value, |subject| {
        let mut value = subject.clone();
        let Some(files) = value
            .as_object_mut()
            .and_then(|o| o.remove("criterion_files"))
        else {
            return Ok(value);
        };
        if value["format_version"] == 1 {
            // A first independent write can coexist with a historical overall review.
            return Ok(value);
        }
        if value["format_version"] != 3 || files.as_object().map(Map::len) != Some(2) {
            return Err(io::Error::other(
                "invalid or incomplete requirement criteria",
            ));
        }
        for name in NAMES {
            value["criteria"][name] = load(path, name, &files[name])?;
        }
        value["format_version"] = json!(2);
        Ok(value)
    })
}

/// Prepare the subject file without publishing any of its criterion records.
// {impl}`requirements.authoring.submission`
pub(crate) fn subject_file(mut value: Value) -> io::Result<Value> {
    let Some(criteria) = value.as_object_mut().and_then(|o| o.remove("criteria")) else {
        return Ok(value);
    };
    let (judgment, _) = combine_criteria(&criteria)?.evidence()?;
    if value["determination"] != judgment.to_value() {
        return Err(io::Error::other(
            "requirement judgment does not match its criteria",
        ));
    }
    for name in NAMES {
        value["criterion_files"][name] = json!(digest(&criteria[name])?);
    }
    value["format_version"] = json!(3);
    Ok(value)
}

// {impl}`requirements.authoring.submission.aggregation`
// {impl}`requirements.authoring.submission.criteria`
/// Publish the prepared criterion records while holding the subject's writer lock.
pub(crate) fn save_members(path: &Path, value: &Value) -> io::Result<()> {
    if let Some(criteria) = value.get("criteria") {
        for name in NAMES {
            save(path, name, &criteria[name])?;
        }
    }
    Ok(())
}

fn save(path: &Path, name: &str, record: &Value) -> io::Result<Value> {
    let hash = digest(record)?;
    let file = directory(path).join(name).join(format!("{hash}.json"));
    // Repair a damaged object on explicit reauthoring. Never rewrite an identical sibling.
    if fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .as_ref()
        != Some(record)
    {
        write_atomic(&file, record)?;
    }
    Ok(json!(hash))
}

/// Serialize read-modify-write publication by independent SDK callers.
pub(crate) fn publication_lock(path: &Path, value: &Value) -> io::Result<Option<PublicationLock>> {
    if value.get("criteria").is_some() || directory(path).exists() {
        lock(path).map(Some)
    } else {
        Ok(None)
    }
}

pub(crate) struct PublicationLock {
    path: PathBuf,
    _lock: fs::File,
}

impl Drop for PublicationLock {
    fn drop(&mut self) {
        // The manifest on disk determines which files survived a failed,
        // cancelled or successful publication. Remove only our object names.
        let subject: Value = match fs::read(&self.path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(_) => return,
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(_) => return,
        };
        for name in NAMES {
            let dir = directory(&self.path).join(name);
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let file = entry.path();
                if file.extension().is_some_and(|ext| ext == "json")
                    && let Some(hash) = file.file_stem().and_then(|s| s.to_str())
                    && hex_digest(hash)
                    && Some(hash) != subject["criterion_files"][name].as_str()
                {
                    let _ = fs::remove_file(file);
                }
            }
        }
    }
}

fn lock(path: &Path) -> io::Result<PublicationLock> {
    let dir = directory(path);
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    let lock = fs::File::open(dir)?;
    #[cfg(not(unix))]
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".lock"))?;
    lock.lock()?;
    Ok(PublicationLock {
        path: path.to_owned(),
        _lock: lock,
    })
}

// {impl}`requirements.authoring.submission.aggregation`
// {impl}`requirements.authoring.submission.criteria`
pub(crate) fn store(
    domain: &HabeasDomain,
    id: &RequirementId,
    path: &Path,
    name: &str,
    record: &Review,
) -> io::Result<()> {
    if domain
        .definitions
        .get(&id.0)
        .is_some_and(|definition| !crate::evidence::reviews_both_dimensions(definition))
    {
        return Err(io::Error::other(
            "independent criteria require a non-distributed requirement",
        ));
    }
    serde_json::from_value::<AssessmentResult>(record.output.clone())?.evidence()?;
    let _lock = lock(path)?;
    let mut subject: Value = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e),
    };
    let sibling = NAMES.into_iter().find(|n| *n != name).unwrap();
    if !subject.is_object() {
        return Err(io::Error::other("expected an evidence object"));
    }
    let Some(other) = criterion_value(path, &subject, sibling)? else {
        if subject.get("determination").is_some() {
            subject = encode(&decode(
                &expand(path, subject)?,
                &HabeasNode::Requirement(id.clone()),
            )?)?;
        }
        if subject.get("format_version").is_none() {
            subject["format_version"] = json!(3);
        }
        subject["criterion_files"][name] = save(path, name, &serde_json::to_value(record)?)?;
        return write_atomic(path, &subject);
    };
    let criteria = json!({(name):record, (sibling):other});
    let combined = combine_criteria(&criteria)?;
    let (judgment, rationale) = combined.evidence()?;
    let previous = criterion_value(path, &subject, name)?
        .map(serde_json::from_value::<Review>)
        .transpose()?;
    let other: Review = serde_json::from_value(other)?;
    let mut aggregate = if previous.is_some() {
        let value = expand(path, subject)?;
        decode(&value, &HabeasNode::Requirement(id.clone()))?
    } else {
        let declaration = domain
            .definitions
            .get(&id.0)
            .ok_or_else(|| io::Error::other(format!("unknown requirement {}", id.0)))?;
        Record::new(
            Some(crate::sdk::review_version()),
            vec![],
            json!({"requirement":declaration.text,"references":domain.reference_set(id)?,"inputs":[]}),
        )
    };
    // Retain additional observations made by confirmation, and replace the old
    // criterion trace. A shared observation is reintroduced by its sibling.
    if let Some(previous) = &previous {
        aggregate
            .dependencies
            .retain(|dep| !previous.dependencies.contains(dep));
    }
    for dep in &other.dependencies {
        if !aggregate.dependencies.contains(dep) {
            aggregate.dependencies.push(dep.clone());
        }
    }
    let inputs = aggregate.output["inputs"].as_array_mut().unwrap();
    inputs.retain(|input| {
        let node = crate::inputs::InputSelector::from_input(input).map(|s| HabeasNode::from(&s));
        let observes_node = |dep: &Dependency<HabeasNode, HabeasEdgeLabel>| {
            matches!(dep, Dependency::Node(n, _) if Some(n) == node.as_ref())
        };
        // Authoring may include application inputs without an SDK node observation.
        previous.as_ref().is_none_or(|r| !r.dependencies.iter().any(observes_node))
            || aggregate.dependencies.iter().any(observes_node)
    });
    for dep in &record.dependencies {
        if !aggregate.dependencies.contains(dep) {
            aggregate.dependencies.push(dep.clone());
        }
    }
    for dep in &aggregate.dependencies {
        let Dependency::Node(node, observed) = dep else {
            continue;
        };
        let Ok(selector) = node.selector() else {
            continue;
        };
        let Ok(resolved) = selector.resolve(&domain.root, &domain.definitions, &domain.outlines)
        else {
            continue;
        };
        let input = selector.to_input(&resolved);
        if (crate::sdk::input_fingerprint(&input) == *observed
            || matches!(node, HabeasNode::Source(_))
                && domain
                    .node_content(&domain.cache().intern_node(node.clone()))
                    .is_ok_and(|contents| contents.fingerprint() == *observed))
            && !inputs.contains(&input)
        {
            inputs.push(input);
        }
    }
    aggregate.output["determination"] = judgment.to_value();
    aggregate.output["rationale"] = json!(rationale);
    aggregate.output["criteria"] = criteria;
    if let Some(context) = aggregate.output.get_mut("review_context") {
        // An independent SDK write supplies its own result without an authoring decision.
        for field in ["decisions", "fresh"] {
            if let Some(entries) = context.get_mut(field).and_then(Value::as_object_mut) {
                entries.remove(name);
            }
        }
        if let Some(reused) = context.get_mut("reused").and_then(Value::as_array_mut) {
            reused.retain(|entry| entry != name);
        }
    }
    aggregate
        .output
        .as_object_mut()
        .unwrap()
        .remove("corrections");
    if let AssessmentResult::Failed { corrections } = combined {
        aggregate.output["corrections"] = json!(corrections);
    }
    super::publish_locked(path, encode(&aggregate)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use trust_but_verify::graph::{CriterionPath, CriterionVersion, Fingerprint};

    // {test}`requirements.authoring.submission.aggregation`
    // {test}`requirements.authoring.submission`
    // {test}`requirements.sdk.habeas.evidence_format`
    #[tokio::test]
    async fn independent_writes_publish_only_complete_judgments_and_preserve_the_sibling() {
        let project = crate::authoring::inputs::tests::project();
        let graph = HabeasDomain::discover(project.path()).unwrap();
        let subject = HabeasNode::Requirement(RequirementId("requirements.ready".into()));
        let path = subject.evidence_path(project.path()).unwrap();
        let node = graph.cache().intern_node(subject.clone());
        let overall = subject.review_criterion();
        let structural = CriterionPath::new(vec!["structural".into()]);
        let behavioral = CriterionPath::new(vec!["behavioral".into()]);
        let success = Review::new(
            Some(CriterionVersion::new("structure-2")),
            vec![Dependency::Node(
                subject.clone(),
                Fingerprint::new("historical".into(), "unchanged".into()),
            )],
            json!({"status":"success","rationale":"The interface is present."}),
        );
        let gap = Review::new(
            None,
            vec![],
            json!({"status":"acknowledged_gap","entries":["#12"],"rationale":"Tracked boundary case."}),
        );
        let failure = Review::new(
            Some(CriterionVersion::new("behavior-3")),
            vec![],
            json!({"status":"failed","corrections":[{"kind":"manual","instruction":"Exercise the boundary.","rationale":"The boundary is untested."}]}),
        );
        graph
            .store_evidence(&node, &structural, &success)
            .await
            .unwrap();
        assert!(
            graph
                .load_evidence(&node, &behavioral)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            graph
                .load_evidence(&node, &overall)
                .await
                .unwrap()
                .is_none()
        );
        graph
            .store_evidence(&node, &behavioral, &gap)
            .await
            .unwrap();
        let persisted_gap = graph
            .load_evidence(&node, &behavioral)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(&persisted_gap).unwrap(),
            serde_json::to_value(&gap).unwrap()
        );
        let load_subject = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
        let manifest = load_subject();
        assert_eq!(manifest["format_version"], 3);
        assert!(manifest.get("criteria").is_none());
        assert_eq!(manifest["determination"], json!({"FIXME":["#12"]}));
        let sibling = manifest["criterion_files"]["structural"].as_str().unwrap();
        let file = directory(&path)
            .join("structural")
            .join(format!("{sibling}.json"));
        let bytes = fs::read(&file).unwrap();
        graph
            .store_evidence(&node, &behavioral, &failure)
            .await
            .unwrap();
        assert_eq!(load_subject()["criterion_files"]["structural"], sibling);
        assert_eq!(fs::read(&file).unwrap(), bytes);
        for (key, expected) in [(&structural, &success), (&behavioral, &failure)] {
            let actual = graph.load_evidence(&node, key).await.unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
        let combined = graph.load_evidence(&node, &overall).await.unwrap().unwrap();
        assert_eq!(combined.output["determination"], false);
        assert_eq!(
            combined.output["corrections"],
            failure.output["corrections"]
        );
        assert_eq!(combined.dependencies, success.dependencies);
        assert_eq!(
            fs::read_dir(directory(&path).join("behavioral"))
                .unwrap()
                .count(),
            1
        );

        // A bundled predecessor keeps its precise observations on the first
        // independent write, even though its historical fingerprint is stale.
        let mut bundle = expand(&path, load_subject()).unwrap();
        bundle["review_context"] = json!({
            "decisions":{"structural":{"decision":"retained"},"behavioral":{"decision":"overturned"}},
            "reused":["structural","behavioral"]
        });
        write_atomic(&path, &bundle).unwrap();
        fs::remove_dir_all(directory(&path)).unwrap();
        graph
            .store_evidence(&node, &behavioral, &gap)
            .await
            .unwrap();
        assert_eq!(fs::read(file).unwrap(), bytes);
        assert_eq!(load_subject()["determination"], json!({"FIXME":["#12"]}));
        let context = &load_subject()["review_context"];
        assert_eq!(
            context["decisions"],
            json!({"structural":{"decision":"retained"}})
        );
        assert_eq!(context["reused"], json!(["structural"]));
    }

    // {test}`requirements.sdk.habeas.evidence_conversion.atomic`
    #[test]
    fn failed_publication_keeps_the_previous_pair_and_discards_unpublished_records() {
        let project = tempfile::tempdir().unwrap();
        let path = project.path().join("ready.json");
        let success = json!({"revision":"*", "dependencies":[], "output":{"status":"success","rationale":"Reviewed."}});
        let mut evidence =
            json!({"determination":true, "criteria":{"structural":success,"behavioral":success}});
        super::super::publish(&path, evidence.clone()).unwrap();
        let before = fs::read(&path).unwrap();
        let old = serde_json::from_slice::<Value>(&before).unwrap();
        evidence["criteria"]["structural"]["output"]["rationale"] = json!("Updated structure.");
        evidence["criteria"]["behavioral"]["output"]["rationale"] = json!("Updated behavior.");
        let blocked = directory(&path).join("behavioral").join(format!(
            "{}.json",
            digest(&evidence["criteria"]["behavioral"]).unwrap()
        ));
        fs::create_dir(&blocked).unwrap();
        assert!(super::super::publish(&path, evidence.clone()).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(
            expand(&path, old.clone()).unwrap()["criteria"]["structural"],
            success
        );
        assert_eq!(
            fs::read_dir(directory(&path).join("structural"))
                .unwrap()
                .count(),
            1
        );
        fs::remove_dir(blocked).unwrap();
        super::super::publish(&path, evidence.clone()).unwrap();
        // A reader which captured the previous manifest retries against the new pair.
        assert_eq!(
            expand(&path, old).unwrap()["criteria"],
            evidence["criteria"]
        );
    }

    // {test}`requirements.authoring.submission.aggregation`
    // {test}`requirements.sdk.habeas.evidence_conversion.provenance`
    #[tokio::test]
    async fn subject_only_judgment_remains_available_until_both_criteria_exist() {
        let project = crate::authoring::inputs::tests::project();
        let graph = HabeasDomain::discover(project.path()).unwrap();
        let subject = HabeasNode::Requirement(RequirementId("requirements.ready".into()));
        let path = subject.evidence_path(project.path()).unwrap();
        let node = graph.cache().intern_node(subject.clone());
        let legacy = json!({"requirement":"Historical requirement","references":"0".repeat(64),"inputs":[],"determination":false,"rationale":"Original finding."});
        write_atomic(&path, &legacy).unwrap();
        let success = Review::new(
            None,
            vec![],
            json!({"status":"success","rationale":"Independently reviewed."}),
        );
        for name in NAMES {
            let criterion = CriterionPath::new(vec![name.into()]);
            assert!(
                graph
                    .load_evidence(&node, &criterion)
                    .await
                    .unwrap()
                    .is_none()
            );
            graph
                .store_evidence(&node, &criterion, &success)
                .await
                .unwrap();
            let overall = graph
                .load_evidence(&node, &subject.review_criterion())
                .await
                .unwrap()
                .unwrap();
            if name == "structural" {
                assert_eq!(overall.output, legacy);
            } else {
                assert_eq!(overall.output["determination"], true);
            }
        }
    }
}
