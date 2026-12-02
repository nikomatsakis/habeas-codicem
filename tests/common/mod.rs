use std::fs;
use std::path::Path;

// {cite}`habeas:util`
pub fn coverage_setup(root: &Path) {
    let (path, source) = habeas::execution_coverage::configure(root).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
}

/// Read the portable record used by fixtures that inspect or edit a whole review.
#[allow(dead_code)]
pub fn subject_record(path: &Path) -> serde_json::Value {
    let mut subject: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    if subject["format_version"] == 3 {
        let files = subject
            .as_object_mut()
            .unwrap()
            .remove("criterion_files")
            .unwrap();
        let dir = path
            .parent()
            .unwrap()
            .join("criteria")
            .join(path.file_stem().unwrap());
        for (name, hash) in files.as_object().unwrap() {
            let file = dir
                .join(name)
                .join(format!("{}.json", hash.as_str().unwrap()));
            subject["criteria"][name] = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        }
        subject["format_version"] = 2.into();
    }
    subject
}

/// The opening places the precedent JSON after the subject label and before the SDK's node bodies.
#[allow(dead_code)]
pub fn precedent(subject: &str) -> serde_json::Value {
    let text = subject.split_once('\n').unwrap().1;
    serde_json::Deserializer::from_str(text)
        .into_iter()
        .next()
        .unwrap()
        .unwrap()
}
