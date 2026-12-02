//! A collection's settings as `GET /collections/<c>` reports them, read the
//! way several features need them: each dense vector's own settings, the
//! sparse ones, and whether a vector is quantized or kept on disk.

use dbine_driver_elasticsearch::json::J;

/// Each dense vector of `info` with its settings; the unnamed one is `""`.
pub fn dense(info: &J) -> Vec<(String, &J)> {
    match info.at(&["config", "params", "vectors"]) {
        Some(v) if v.get("size").is_some() => vec![(String::new(), v)],
        Some(J::Obj(named)) => named.iter().map(|(n, v)| (n.clone(), v)).collect(),
        _ => Vec::new(),
    }
}

/// Each sparse vector of `info` with its settings.
pub fn sparse(info: &J) -> Vec<(String, &J)> {
    match info.at(&["config", "params", "sparse_vectors"]) {
        Some(J::Obj(named)) => named.iter().map(|(n, v)| (n.clone(), v)).collect(),
        _ => Vec::new(),
    }
}

fn set(v: Option<&J>) -> Option<&J> {
    v.filter(|v| !matches!(v, J::Null))
}

/// The quantization a dense vector uses: its own, else the collection's.
pub fn quantization<'a>(info: &'a J, vector: &'a J) -> Option<&'a J> {
    set(vector.get("quantization_config")).or(set(info.at(&["config", "quantization_config"])))
}

/// The HNSW settings of a dense vector: its own over the collection's.
pub fn hnsw<'a>(info: &'a J, vector: &'a J, key: &str) -> Option<&'a J> {
    set(vector.at(&["hnsw_config", key])).or(set(info.at(&["config", "hnsw_config", key])))
}

/// Bytes per dimension of a dense vector's `datatype`.
pub fn element_bytes(vector: &J) -> f64 {
    match vector.get("datatype").and_then(J::as_str) {
        Some("uint8") => 1.0,
        Some("float16") => 2.0,
        _ => 4.0,
    }
}

/// A collection's `points_count`.
pub fn points(info: &J) -> u64 {
    info.get("points_count").and_then(J::as_u64).unwrap_or(0)
}

/// A setting of the optimizer (`optimizer_config.<key>`).
pub fn optimizer<'a>(info: &'a J, key: &str) -> Option<&'a J> {
    set(info.at(&["config", "optimizer_config", key]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_and_their_settings() {
        let info = J::parse(r#"{"points_count":7,"config":{"params":{"vectors":{"a":{"size":3,"datatype":"uint8","hnsw_config":{"m":32}},"b":{"size":2,"quantization_config":{"binary":{}}}},"sparse_vectors":{"s":{}}},
            "hnsw_config":{"m":16,"ef_construct":100},"quantization_config":{"scalar":{"type":"int8"}},"optimizer_config":{"indexing_threshold":0}}}"#).unwrap();
        let d = dense(&info);
        assert_eq!(
            d.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(element_bytes(d[0].1), 1.0);
        assert_eq!(hnsw(&info, d[0].1, "m").and_then(J::as_u64), Some(32));
        assert_eq!(hnsw(&info, d[1].1, "m").and_then(J::as_u64), Some(16));
        assert!(quantization(&info, d[0].1).unwrap().get("scalar").is_some());
        assert!(quantization(&info, d[1].1).unwrap().get("binary").is_some());
        assert_eq!(sparse(&info).len(), 1);
        assert_eq!(points(&info), 7);
        assert_eq!(
            optimizer(&info, "indexing_threshold").and_then(J::as_u64),
            Some(0)
        );
        let one =
            J::parse(r#"{"config":{"params":{"vectors":{"size":4,"distance":"Dot"}}}}"#).unwrap();
        assert_eq!(dense(&one)[0].0, "");
        assert!(quantization(&one, dense(&one)[0].1).is_none());
    }
}
