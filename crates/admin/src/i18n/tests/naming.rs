//! The product-name gates.
//!
//! The central fleet manager is called the **KynoCDN Console** — in
//! the operator's language and in the code. Two gates keep the old
//! name out:
//!
//! 1. **The catalog** — a value that still spells the old name tells
//!    the operator that two products manage the node.
//! 2. **The templates** — a template that spells it does the same,
//!    and it gets there without asking the catalog.
//!
//! Both gates read the shipped artefacts — the catalogs and the
//! templates — so the wording they police is the wording the
//! operator actually reads.
//!
//! The identifiers keep their names on purpose: the `?tab=dashboard`
//! query parameter, the `nav.dashboard` catalog key, the
//! `active_tab == "dashboard"` comparison, the element ids and the
//! route paths are internal, and the operator never reads them. The
//! template gate therefore looks for the old name as **prose**, not as
//! a substring of every identifier.

use crate::i18n::Lang;
use crate::i18n::catalog::catalog_for;
use crate::i18n::tests::{crate_root, files_with_extension};

/// The old English product name.
///
/// The catalog gate is case-insensitive on purpose: a value that
/// spells the old name in the lower case names the product just as much
/// as one that spells it in title case.
const OLD_NAME: &str = "dashboard";

/// The old Chinese product name.
const OLD_NAME_ZH: &str = "仪表盘";

/// The literals a template may not carry.
///
/// The list holds **prose**, not patterns: the identifiers that stay
/// are none of them, so they pass the gate.
const OLD_NAME_PROSE: &[&str] = &["Dashboard", "the dashboard", "dashboard's", "仪表盘"];

/// The catalog must not name the central manager by its old name.
///
/// The gate walks **both** catalogs: the English one and the Chinese
/// one, which carry the same key set — a name that survives in one
/// of them is still a name the operator reads.
#[test]
fn no_catalog_value_names_the_old_product() {
    for lang in Lang::ALL {
        for (key, value) in catalog_for(lang) {
            assert!(
                !value.to_lowercase().contains(OLD_NAME),
                "the {lang:?} value of {key} still names the central manager the old \
                 way: {value:?}"
            );
            assert!(
                !value.contains(OLD_NAME_ZH),
                "the {lang:?} value of {key} still names the central manager the old \
                 way: {value:?}"
            );
        }
    }
}

/// The templates must not carry the old product name.
///
/// The gate walks every template under `crates/admin/templates/` and
/// reports the file and the line of every hit, so the next reader
/// does not have to search for it.
#[test]
fn no_template_carries_the_old_product_name() {
    let mut found: Vec<String> = Vec::new();
    for path in files_with_extension(&crate_root().join("templates"), &["html"]) {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file = path
            .strip_prefix(crate_root())
            .unwrap_or(&path)
            .display()
            .to_string();
        for needle in OLD_NAME_PROSE {
            for (number, line) in body.lines().enumerate() {
                if line.contains(needle) {
                    found.push(format!("{file}:{}: {needle:?}", number + 1));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "these templates still carry the old product name — the product name comes \
         from the catalog:\n{}",
        found.join("\n")
    );
}
