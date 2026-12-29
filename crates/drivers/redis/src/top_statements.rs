//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) from
//! `INFO commandstats`, always on in every engine of the family: calls and
//! time of each command since the server started (or `CONFIG RESETSTAT`).
//! A command is counted without its arguments, so nobody's keys show. The
//! `SLOWLOG` isn't a ranking (the last slow calls, one by one): it stays in
//! the monitor.

use crate::monitor::{pairs, parse_info};
use crate::{shape, RedisSession};
use dbine_driver::monitor::num;
use dbine_driver::{
    Result, TopStatement, TopStatements, TopStatementsOptions, TopStatementsOrder,
    TopStatementsSupport,
};
use std::collections::HashMap;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: false,
    waits: false,
    plans: false,
    force_plan: false,
};

fn statements(info: &HashMap<String, String>, opts: &TopStatementsOptions) -> Vec<TopStatement> {
    let mut list: Vec<TopStatement> = info
        .iter()
        .filter_map(|(k, v)| {
            let name = k.strip_prefix("cmdstat_")?;
            let p = pairs(v);
            let figure = |k: &str| p.get(k).and_then(|x| num(x));
            let runs = figure("calls").filter(|n| *n > 0.0)?;
            // Redis 7 on, and only the percentiles the server is set to.
            let p95 = info
                .get(&format!("latency_percentiles_usec_{name}"))
                .and_then(|l| num(pairs(l).get("p95")?));
            Some(TopStatement {
                id: name.to_string(),
                // `config|get` is the subcommand.
                text: name.replace('|', " ").to_uppercase(),
                runs: runs as u64,
                total_ms: figure("usec")? / 1e3,
                p95_ms: p95.map(|us| us / 1e3),
                ..Default::default()
            })
        })
        .collect();
    let by = |t: &TopStatement| match opts.order_by {
        TopStatementsOrder::Mean => t.total_ms / t.runs as f64,
        TopStatementsOrder::Runs => t.runs as f64,
        _ => t.total_ms,
    };
    list.sort_by(|a, b| by(b).total_cmp(&by(a)).then(a.id.cmp(&b.id)));
    list.truncate(opts.limit() as usize);
    list
}

pub(crate) async fn read(
    s: &mut RedisSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let mut out = TopStatements {
        source: "INFO commandstats".into(),
        support: SUPPORT,
        read_at: Some(now),
        ..Default::default()
    };
    let info = match s.run(&[b"INFO", b"all"]).await {
        Ok(v) => parse_info(&shape::text_of(&v)),
        Err(e) if !e.is_query() => return Err(e),
        Err(e) => {
            out.notes.push(format!(
                "No se pudo leer INFO commandstats (hace falta el permiso sobre el comando INFO): {e}"
            ));
            return Ok(out);
        }
    };
    out.counters_since = info
        .get("uptime_in_seconds")
        .and_then(|v| num(v))
        .map(|up| now - (up * 1e3) as i64);
    out.since = out.counters_since;
    out.statements = statements(&info, opts);
    out.notes.push(
        "El servidor suma por comando, sin sus argumentos, desde que arrancó o desde el último CONFIG RESETSTAT."
            .into(),
    );
    if info.get("cluster_enabled").map(String::as_str) == Some("1") {
        out.notes
            .push("En un cluster son las cifras del nodo al que está conectado DBine.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_rank_by_the_time_they_took() {
        let info = parse_info(
            "# Commandstats\r\ncmdstat_get:calls=10,usec=9000,usec_per_call=900.00,rejected_calls=0\r\n\
             cmdstat_config|get:calls=20,usec=300,usec_per_call=15.00\r\ncmdstat_set:calls=0,usec=0\r\n\
             # Latencystats\r\nlatency_percentiles_usec_get:p50=1.003,p95=4000,p99=5000\r\n",
        );
        let l = statements(&info, &Default::default());
        assert_eq!(l.len(), 2);
        assert_eq!(
            (l[0].text.as_str(), l[0].runs, l[0].total_ms),
            ("GET", 10, 9.0)
        );
        assert_eq!((l[0].p95_ms, l[0].cpu_ms), (Some(4.0), None));
        assert_eq!((l[1].text.as_str(), l[1].p95_ms), ("CONFIG GET", None));
        let by_runs = TopStatementsOptions {
            order_by: TopStatementsOrder::Runs,
            limit: 1,
            ..Default::default()
        };
        assert_eq!(statements(&info, &by_runs)[0].id, "config|get");
    }
}
