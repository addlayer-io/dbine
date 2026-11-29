//! Milvus's `/metrics` (on the management port), in the Prometheus text
//! format: one sample per line, `name{label="value",…} number`, comments
//! starting with `#`.

/// One line of the exposition.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub name: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

impl Sample {
    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Every sample of `text`; lines that aren't one are skipped.
pub fn parse(text: &str) -> Vec<Sample> {
    text.lines().filter_map(line).collect()
}

fn line(l: &str) -> Option<Sample> {
    let l = l.trim();
    if l.is_empty() || l.starts_with('#') {
        return None;
    }
    let name_end = l.find(['{', ' '])?;
    let name = &l[..name_end];
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
    {
        return None;
    }
    let mut rest = &l[name_end..];
    let mut labels = Vec::new();
    if let Some(r) = rest.strip_prefix('{') {
        let (parsed, after) = label_set(r)?;
        labels = parsed;
        rest = after;
    }
    // The value, then an optional timestamp.
    let value = rest.split_whitespace().next()?.parse::<f64>().ok()?;
    Some(Sample {
        name: name.to_string(),
        labels,
        value,
    })
}

/// `key="value",…}` → the labels and what follows the `}`.
fn label_set(mut r: &str) -> Option<(Vec<(String, String)>, &str)> {
    let mut out = Vec::new();
    loop {
        r = r.trim_start_matches([',', ' ']);
        if let Some(after) = r.strip_prefix('}') {
            return Some((out, after));
        }
        let eq = r.find('=')?;
        let key = r[..eq].trim().to_string();
        let mut chars = r[eq + 1..].char_indices();
        if chars.next()?.1 != '"' {
            return None;
        }
        let mut value = String::new();
        let mut end = None;
        let mut escaped = false;
        for (i, c) in chars {
            match (escaped, c) {
                (true, 'n') => {
                    value.push('\n');
                    escaped = false;
                }
                (true, c) => {
                    value.push(c);
                    escaped = false;
                }
                (false, '\\') => escaped = true,
                (false, '"') => {
                    end = Some(i);
                    break;
                }
                (false, c) => value.push(c),
            }
        }
        out.push((key, value));
        r = &r[eq + 1 + end? + 1..];
    }
}

/// The sum of the samples named `name`; `None` when there's none.
pub fn sum(samples: &[Sample], name: &str) -> Option<f64> {
    let values: Vec<f64> = samples
        .iter()
        .filter(|s| s.name == name && s.value.is_finite())
        .map(|s| s.value)
        .collect();
    (!values.is_empty()).then(|| values.iter().sum())
}

/// The samples named `name`, by the value of their label `label`, summed
/// when several share it, in order of appearance.
pub fn by_label(samples: &[Sample], name: &str, label: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for s in samples
        .iter()
        .filter(|s| s.name == name && s.value.is_finite())
    {
        let Some(key) = s.label(label) else { continue };
        match out.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v += s.value,
            None => out.push((key.to_string(), s.value)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"# HELP app_info information about the server
# TYPE app_info gauge
app_info{name="milvus",version="2.6.27"} 1
collections_total 3
collection_points{id="demo"} 2
collection_points{id="a \"b\""} 5
collection_vectors{collection="demo",vector="image"} 2
collection_vectors{collection="demo",vector="text"} 3
rest_responses_total{method="GET",endpoint="/collections",status="200"} 16
rest_responses_total{method="GET",endpoint="/x",status="404"} 1
memory_resident_bytes 3.843e8
weird line
process_open_fds NaN
"#;

    #[test]
    fn samples_and_their_labels() {
        let s = parse(TEXT);
        assert_eq!(s.len(), 10, "{s:?}");
        assert_eq!(s[0].name, "app_info");
        assert_eq!(s[0].label("version"), Some("2.6.27"));
        assert_eq!(
            s[1],
            Sample {
                name: "collections_total".into(),
                labels: vec![],
                value: 3.0
            }
        );
        // Escaped quotes inside a label value.
        assert_eq!(s[3].label("id"), Some("a \"b\""));
        assert_eq!(sum(&s, "memory_resident_bytes"), Some(384_300_000.0));
        assert_eq!(sum(&s, "rest_responses_total"), Some(17.0));
        assert_eq!(sum(&s, "nothing"), None);
        // NaN is no number.
        assert_eq!(sum(&s, "process_open_fds"), None);
        assert_eq!(
            by_label(&s, "collection_vectors", "collection"),
            [("demo".to_string(), 5.0)]
        );
        assert_eq!(
            by_label(&s, "collection_points", "id"),
            [("demo".to_string(), 2.0), ("a \"b\"".to_string(), 5.0)]
        );
    }
}
