//! What makes a connection production: one tag set for the whole app.
//!
//! Scheduled tasks, subsets, notebooks and the AI/MCP cap read it here; the
//! UI gets it through the `production_tags` command.

/// The tags that mark a production connection, compared lowercase on the
/// trimmed tag.
pub const PRODUCTION_TAGS: &[&str] = &["prod", "production", "prd", "produccion", "producción"];

/// The tag DBine itself gives a production connection (an Enterprise
/// profile marked production).
pub const PROD_TAG: &str = "prod";

/// Whether a tag marks production, in any case and with any spacing.
pub fn is_production_tag(tag: &str) -> bool {
    let tag = tag.trim().to_lowercase();
    PRODUCTION_TAGS.contains(&tag.as_str())
}

/// The first production tag among `tags`, trimmed, as the user wrote it.
pub fn production_tag(tags: &[String]) -> Option<&str> {
    tags.iter().find(|t| is_production_tag(t)).map(|t| t.trim())
}

/// Whether any of `tags` marks production.
pub fn is_production(tags: &[String]) -> bool {
    production_tag(tags).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_tags_any_case_and_spacing() {
        for t in [
            "prod",
            "PROD",
            " Production ",
            "prd",
            "produccion",
            "Producción",
            "PRODUCCIÓN",
        ] {
            assert!(is_production_tag(t), "{t}");
        }
        for t in ["preprod", "prod-eu", "staging", "", "producto"] {
            assert!(!is_production_tag(t), "{t}");
        }
        let tags = vec!["dev".to_string(), " Producción ".to_string()];
        assert_eq!(production_tag(&tags), Some("Producción"));
        assert!(is_production(&tags) && !is_production(&[]));
    }
}
