//! Built-in definitions named `habeas:<name>`, available in every project.

use std::sync::OnceLock;

use crate::ReferenceKind;

/// A built-in definition: fixed text and the roles that may reference it.
// {cite}`habeas:util`
pub(crate) struct Builtin {
    pub(crate) name: &'static str,
    pub(crate) roles: &'static [ReferenceKind],
}

/// Every built-in definition.
pub(crate) const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "habeas:validate",
        roles: &[ReferenceKind::Test],
    },
    Builtin {
        name: "habeas:util",
        roles: &[ReferenceKind::Cite],
    },
    Builtin {
        name: "habeas:coverage",
        roles: &[ReferenceKind::Cite],
    },
];

/// Whether a name has the reserved built-in form `habeas:<name>`.
// {cite}`habeas:util`
pub(crate) fn is_builtin_name(name: &str) -> bool {
    name.strip_prefix("habeas:").is_some_and(crate::valid_name)
}

/// The built-in definition with a name, if any.
// {cite}`habeas:util`
pub(crate) fn builtin(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|builtin| builtin.name == name)
}

impl Builtin {
    /// The built-in's fixed text, as quoted in its requirement.
    pub(crate) fn text(&self) -> &'static str {
        static VALIDATE: OnceLock<String> = OnceLock::new();
        static UTIL: OnceLock<String> = OnceLock::new();
        static COVERAGE: OnceLock<String> = OnceLock::new();
        // Keep the approved requirement text as the sole source.
        let chapter = include_str!("../md/requirements/references.md");
        match self.name {
            "habeas:validate" => VALIDATE.get_or_init(|| {
                quoted_text(
                    include_str!("../md/requirements/cli.md"),
                    ":::{req} setup.validation_test",
                )
            }),
            "habeas:util" => UTIL.get_or_init(|| quoted_text(chapter, ":::{req} util")),
            "habeas:coverage" => COVERAGE.get_or_init(|| {
                quoted_text(
                    include_str!("../md/requirements/test-coverage.md"),
                    ":::{req} check.exceptions.anchor",
                )
            }),
            _ => unreachable!("every built-in has text"),
        }
    }

    /// Checks a reference to this built-in, returning the problem when its
    /// role is not permitted.
    // {cite}`habeas:util`
    pub(crate) fn check(&self, kind: ReferenceKind) -> Result<(), String> {
        if !self.roles.contains(&kind) {
            return Err(format!(
                "built-in {} may only be referenced with {}",
                self.name,
                self.roles
                    .iter()
                    .map(|role| format!("{{{}}}", role.label()))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ));
        }
        Ok(())
    }
}

/// The first block quote after `marker` in a chapter, without its `> `
/// prefixes, joined as one paragraph.
// {cite}`habeas:util`
fn quoted_text(chapter: &str, marker: &str) -> String {
    let start = chapter.find(marker).expect("approved built-in text");
    chapter[start..]
        .lines()
        .skip_while(|line| !line.starts_with('>'))
        .take_while(|line| line.starts_with('>'))
        .map(|line| line.trim_start_matches('>').trim())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    // {test}`requirements.test-coverage.check.exceptions.reviews`
    // {test}`requirements.test-coverage.check.exceptions.anchor`
    #[test]
    // {test}`requirements.references.builtin_definitions`
    fn coverage_builtin_uses_the_documented_text_and_only_the_citation_role() {
        let coverage = builtin("habeas:coverage").unwrap();
        assert_eq!(
            coverage.text(),
            quoted_text(
                include_str!("../md/reference.md"),
                "The built-in `habeas:coverage` has this text:",
            )
        );
        assert!(coverage.text().contains("difficulty alone"));
        assert!(coverage.text().contains("file's 80%"));
        assert!(
            coverage
                .text()
                .contains("without conditional build matching")
        );
        assert!(coverage.check(ReferenceKind::Cite).is_ok());
        for kind in [
            ReferenceKind::Impl,
            ReferenceKind::Test,
            ReferenceKind::Fixme,
            ReferenceKind::Term,
        ] {
            assert!(coverage.check(kind).is_err());
        }
        assert_eq!(
            BUILTINS
                .iter()
                .filter(|builtin| builtin.name == "habeas:coverage")
                .count(),
            1
        );
    }

    // {test}`requirements.references.builtin_definitions`
    // {test}`requirements.cli.setup.validation_test`
    #[test]
    fn validation_test_builtin_matches_the_reference_and_permits_only_tests() {
        let builtin = builtin("habeas:validate").unwrap();
        assert_eq!(
            builtin.text(),
            quoted_text(
                include_str!("../md/reference.md"),
                "The built-in `habeas:validate` has this text"
            )
        );
        assert_eq!(builtin.roles, &[ReferenceKind::Test]);
        assert!(builtin.check(ReferenceKind::Test).is_ok());
    }

    // {test}`requirements.references.util`
    // {test}`requirements.references.builtin_definitions`
    #[test]
    fn habeas_util_has_its_approved_text_and_permits_inline_or_fenced_citations() {
        let util = builtin("habeas:util").unwrap();
        assert!(
            util.text()
                .starts_with("Cite this on an item that serves other code, including code outside")
        );
        assert!(
            util.text()
                .ends_with("judges what it does as part of that root.")
        );
        assert!(util.check(ReferenceKind::Cite).is_ok());
        for role in [ReferenceKind::Impl, ReferenceKind::Test] {
            assert!(
                util.check(role)
                    .unwrap_err()
                    .contains("built-in habeas:util may only be referenced with {cite}")
            );
        }
        // The reference documentation quotes the same text.
        let documented = quoted_text(
            include_str!("../md/reference.md"),
            "The built-in `habeas:util` has this text:",
        );
        assert_eq!(documented, util.text());
        // `habeas:none` was removed, so it is an unknown built-in name.
        assert!(builtin("habeas:none").is_none());
        assert!(builtin("habeas:other").is_none());
        assert!(is_builtin_name("habeas:util"));
        assert!(is_builtin_name("habeas:none"));
        assert!(!is_builtin_name("habeas:"));
        assert!(!is_builtin_name("other:util"));
    }
}
