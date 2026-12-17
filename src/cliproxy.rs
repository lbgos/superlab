//! CLIProxy traffic from the llmlog table the usage source reads (`usage`, `usage_ssh`): request,
//! failure and token counts per time bucket, model and provider, failure status codes and latency
//! quantiles. Collected in the background round; `GET /api/cliproxy` serves the cached result.
//!
//! Aggregates plus sanitized model and provider labels only: every statement groups or
//! aggregates, so no request row leaves ClickHouse. The SQL names a fixed column set (time, model,
//! provider, status, durations, token counts); account, client, session, URL and body columns are
//! never selected. HTTP status 0 means no response was recorded and is counted apart from
//! successes (2xx) and failures (400 and up).

mod pricing;

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::activity::{self, Clickhouse, USAGE_TABLE};
use crate::fleet::SshRound;
use crate::status::Source;
use crate::usage_feed::UsageSsh;
use crate::{ApiError, AppState, now};

/// Windows as (key, buckets, bucket seconds). Buckets are aligned to UTC; the newest one is the
/// current, partial step.
pub const PERIODS: [(&str, u64, u64); 4] =
    [("24h", 24, 3600), ("7d", 28, 6 * 3600), ("30d", 30, 86_400), ("90d", 90, 86_400)];
const TOP_GROUPS: usize = 10;
/// Models drawn as their own series; the rest are summed into one.
const SERIES_MODELS: usize = 5;
const STATUS_CODES: usize = 8;
const MAX_ROWS: usize = 2000;
const OK: &str = "status BETWEEN 200 AND 299";
const FAIL: &str = "status >= 400";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Latency {
    /// Time to first upstream byte of successful requests.
    pub ttfb_p50_ms: Option<f64>,
    pub ttfb_p95_ms: Option<f64>,
    /// Whole-request duration of successful requests.
    pub duration_p50_ms: Option<f64>,
    pub duration_p95_ms: Option<f64>,
}

/// Subtotal at standard API token prices for the requested models, never an invoice.
/// Compare priced_requests with the enclosing request count for coverage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub estimated_usd: Option<f64>,
    pub priced_requests: u64,
}

/// One model or provider over a period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub requests: u64,
    pub failures: u64,
    pub no_response: u64,
    pub tokens: Tokens,
    pub cost: Cost,
    pub ttfb_p50_ms: Option<f64>,
    /// The provider that served most requests of a model, or the model most requested from a
    /// provider.
    pub peer: String,
    /// Distinct providers of a model, or models of a provider.
    pub peers: u64,
}

/// Counts per bucket for one model, or for every model outside the top ones (`model: None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Series {
    pub model: Option<String>,
    pub requests: Vec<u64>,
    pub failures: Vec<u64>,
    pub input: Vec<u64>,
    pub output: Vec<u64>,
    pub cache_read: Vec<u64>,
    pub cache_write: Vec<u64>,
    pub reasoning: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusCount {
    pub status: u16,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Period {
    pub key: String,
    /// Start of the first bucket, unix seconds.
    pub from: u64,
    /// Start time of the oldest logged request in the period.
    pub oldest_at: Option<u64>,
    pub step_secs: u64,
    pub buckets: u64,
    pub requests: u64,
    /// HTTP 2xx.
    pub ok: u64,
    /// HTTP 400 and up.
    pub failures: u64,
    /// Status 0: no response recorded.
    pub no_response: u64,
    pub tokens: Tokens,
    pub cost: Cost,
    /// Distinct requested models and providers.
    pub models: u64,
    pub providers: u64,
    pub latency: Latency,
    /// Failure status codes, most frequent first.
    pub statuses: Vec<StatusCount>,
    pub top_models: Vec<Group>,
    pub top_providers: Vec<Group>,
    /// Most requested models first, the remainder last.
    pub series: Vec<Series>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Traffic {
    /// Start time of the newest logged request in the longest period.
    pub newest_at: Option<u64>,
    pub periods: Vec<Period>,
}

fn window(buckets: u64, step: u64, now: u64) -> (u64, u64) {
    let to = (now / step + 1) * step;
    (to - buckets * step, to)
}

/// Every statement, tagged by its `k` column, in one script for `clickhouse-client` stdin.
pub fn query(ch: &Clickhouse, now: u64) -> Result<String> {
    // Validates the configured column names.
    activity::usage_query(ch)?;
    let (t, m) = (&ch.time_column, &ch.model_column);
    let tokens = format!(
        "ifNull(sum({i}), 0) AS tin, ifNull(sum({o}), 0) AS tout, ifNull(sum(cache_read_tokens), 0) AS tcr, \
         ifNull(sum(cache_write_tokens), 0) AS tcw, ifNull(sum(reasoning_tokens), 0) AS trs",
        i = ch.input_column,
        o = ch.output_column,
    );
    let price = pricing::with_price(ch);
    let cost = "count(sl_price) AS priced, coalesce(sum(sl_price), 0) AS units";
    let ttfb = |q: &str| format!("quantileIf({q})(upstream_ttfb_ms, {OK} AND upstream_ttfb_ms > 0)");
    let dur = |q: &str| format!("quantileIf({q})(duration_ms, {OK} AND duration_ms > 0)");
    let from_t = USAGE_TABLE;
    let mut out = String::new();
    let mut push = |s: String| {
        out.push_str(&s);
        out.push_str(" FORMAT JSONEachRow;\n");
    };
    for (key, n, step) in PERIODS {
        let (from, to) = window(n, step, now);
        let win = format!("{t} >= toDateTime({from}) AND {t} < toDateTime({to})");
        push(format!(
            "{price} SELECT 's' AS k, '{key}' AS p, count() AS r, countIf({OK}) AS ok, countIf({FAIL}) AS f, \
             countIf(status = 0) AS nr, {tokens}, {cost}, uniqExact({m}) AS models, uniqExact(provider) AS providers, \
             toUnixTimestamp(min({t})) AS oldest, toUnixTimestamp(max({t})) AS newest, {} AS ttfb50, {} AS ttfb95, \
             {} AS dur50, {} AS dur95 FROM {from_t} WHERE {win}",
            ttfb("0.5"),
            ttfb("0.95"),
            dur("0.5"),
            dur("0.95"),
        ));
        for (tag, col, other) in [("m", m.as_str(), "provider"), ("v", "provider", m.as_str())] {
            push(format!(
                "{price} SELECT '{tag}' AS k, '{key}' AS p, {col} AS grp, count() AS r, countIf({FAIL}) AS f, \
                 countIf(status = 0) AS nr, {tokens}, {cost}, {} AS ttfb50, topK(1)({other})[1] AS peer, \
                 uniqExact({other}) AS peers FROM {from_t} WHERE {win} GROUP BY grp ORDER BY r DESC, grp \
                 LIMIT {TOP_GROUPS}",
                ttfb("0.5"),
            ));
        }
        push(format!(
            "WITH (SELECT groupArray(x) FROM (SELECT {m} AS x FROM {from_t} WHERE {win} GROUP BY x \
             ORDER BY count() DESC, x LIMIT {SERIES_MODELS})) AS top \
             SELECT 'b' AS k, '{key}' AS p, intDiv(toUnixTimestamp({t}), {step}) * {step} AS bucket, \
             has(top, {m}) AS named, if(named, {m}, '') AS grp, count() AS r, countIf({FAIL}) AS f, {tokens} \
             FROM {from_t} WHERE {win} GROUP BY bucket, named, grp ORDER BY bucket, named, grp LIMIT {}",
            n as usize * (SERIES_MODELS + 1),
        ));
        push(format!(
            "SELECT 'c' AS k, '{key}' AS p, status AS code, count() AS n FROM {from_t} WHERE {win} AND {FAIL} \
             GROUP BY code ORDER BY n DESC, code LIMIT {STATUS_CODES}"
        ));
    }
    Ok(out)
}

fn uint(v: &Value, key: &str) -> Result<u64> {
    activity::uint(&v[key]).with_context(|| format!("field {key}"))
}

fn float(v: &Value, key: &str) -> Option<f64> {
    v[key].as_f64().filter(|x| x.is_finite() && *x >= 0.0)
}

fn name(v: &Value, key: &str) -> String {
    let s = activity::label(v[key].as_str().unwrap_or(""));
    if s.is_empty() { "unknown".into() } else { s }
}

fn tokens(v: &Value) -> Result<Tokens> {
    Ok(Tokens {
        input: uint(v, "tin")?,
        output: uint(v, "tout")?,
        cache_read: uint(v, "tcr")?,
        cache_write: uint(v, "tcw")?,
        reasoning: uint(v, "trs")?,
    })
}

fn cost(v: &Value, requests: u64) -> Result<Cost> {
    let priced_requests = uint(v, "priced")?;
    let units = uint(v, "units")?;
    // A known free rate contributes to coverage even when its subtotal is zero.
    ensure!(priced_requests <= requests && (priced_requests > 0 || units == 0), "invalid traffic cost");
    Ok(Cost { estimated_usd: (priced_requests > 0).then_some(units as f64 / pricing::UNITS_PER_USD), priced_requests })
}

fn status(v: &Value) -> Result<u16> {
    u16::try_from(uint(v, "code")?).context("status out of range")
}

impl Series {
    fn new(model: Option<String>, n: usize) -> Self {
        let z = || vec![0; n];
        Self {
            model,
            requests: z(),
            failures: z(),
            input: z(),
            output: z(),
            cache_read: z(),
            cache_write: z(),
            reasoning: z(),
        }
    }

    fn add(&mut self, i: usize, requests: u64, failures: u64, t: &Tokens) {
        self.requests[i] += requests;
        self.failures[i] += failures;
        self.input[i] += t.input;
        self.output[i] += t.output;
        self.cache_read[i] += t.cache_read;
        self.cache_write[i] += t.cache_write;
        self.reasoning[i] += t.reasoning;
    }
}

struct Building {
    period: Period,
    summary: bool,
    named: BTreeMap<String, Series>,
    rest: Option<Series>,
}

/// Parses the tagged rows of [`query`]. Strict: an unknown tag or period, a malformed number or
/// a missing summary fails the whole snapshot. Errors never echo row contents.
pub fn parse(out: &str, now: u64) -> Result<Traffic> {
    let mut periods: Vec<Building> = PERIODS
        .iter()
        .map(|&(key, n, step)| Building {
            period: Period {
                key: key.into(),
                from: window(n, step, now).0,
                oldest_at: None,
                step_secs: step,
                buckets: n,
                requests: 0,
                ok: 0,
                failures: 0,
                no_response: 0,
                tokens: Tokens::default(),
                cost: Cost::default(),
                models: 0,
                providers: 0,
                latency: Latency::default(),
                statuses: Vec::new(),
                top_models: Vec::new(),
                top_providers: Vec::new(),
                series: Vec::new(),
            },
            summary: false,
            named: BTreeMap::new(),
            rest: None,
        })
        .collect();
    let mut newest = 0;
    for (i, line) in out.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        ensure!(i < MAX_ROWS, "traffic output has more than {MAX_ROWS} rows");
        let v: Value = serde_json::from_str(line).context("parse ClickHouse row")?;
        let tag = v["k"].as_str().unwrap_or("");
        let key = v["p"].as_str().unwrap_or("");
        let b = periods.iter_mut().find(|b| b.period.key == key).context("unknown period in traffic row")?;
        let p = &mut b.period;
        match tag {
            "s" => {
                p.requests = uint(&v, "r")?;
                p.ok = uint(&v, "ok")?;
                p.failures = uint(&v, "f")?;
                p.no_response = uint(&v, "nr")?;
                p.tokens = tokens(&v)?;
                p.cost = cost(&v, p.requests)?;
                p.models = uint(&v, "models")?;
                p.providers = uint(&v, "providers")?;
                p.oldest_at = Some(uint(&v, "oldest")?).filter(|t| *t > 0);
                p.latency = Latency {
                    ttfb_p50_ms: float(&v, "ttfb50"),
                    ttfb_p95_ms: float(&v, "ttfb95"),
                    duration_p50_ms: float(&v, "dur50"),
                    duration_p95_ms: float(&v, "dur95"),
                };
                newest = newest.max(uint(&v, "newest")?);
                b.summary = true;
            }
            "m" | "v" => {
                let list = if tag == "m" { &mut p.top_models } else { &mut p.top_providers };
                if list.len() < TOP_GROUPS {
                    let requests = uint(&v, "r")?;
                    list.push(Group {
                        name: name(&v, "grp"),
                        requests,
                        cost: cost(&v, requests)?,
                        failures: uint(&v, "f")?,
                        no_response: uint(&v, "nr")?,
                        tokens: tokens(&v)?,
                        ttfb_p50_ms: float(&v, "ttfb50"),
                        peer: name(&v, "peer"),
                        peers: uint(&v, "peers")?,
                    });
                }
            }
            "b" => {
                let bucket = uint(&v, "bucket")?;
                let n = p.buckets as usize;
                let Some(i) = bucket.checked_sub(p.from).map(|d| (d / p.step_secs) as usize).filter(|i| *i < n) else {
                    continue;
                };
                let named = v["named"].as_bool().unwrap_or(v["named"].as_u64() == Some(1));
                let s = if named {
                    let model = name(&v, "grp");
                    if !b.named.contains_key(&model) && b.named.len() >= SERIES_MODELS {
                        bail!("traffic output names more than {SERIES_MODELS} series models");
                    }
                    b.named.entry(model.clone()).or_insert_with(|| Series::new(Some(model), n))
                } else {
                    b.rest.get_or_insert_with(|| Series::new(None, n))
                };
                s.add(i, uint(&v, "r")?, uint(&v, "f")?, &tokens(&v)?);
            }
            "c" => {
                if p.statuses.len() < STATUS_CODES {
                    p.statuses.push(StatusCount { status: status(&v)?, count: uint(&v, "n")? });
                }
            }
            _ => bail!("unexpected traffic row"),
        }
    }
    let mut out = Vec::with_capacity(periods.len());
    for b in periods {
        ensure!(b.summary, "traffic output is missing the {} summary", b.period.key);
        let mut p = b.period;
        let total = |s: &Series| s.requests.iter().sum::<u64>();
        let mut named: Vec<Series> = b.named.into_values().collect();
        named.sort_by(|a, b| total(b).cmp(&total(a)).then_with(|| a.model.cmp(&b.model)));
        p.series = named.into_iter().chain(b.rest).collect();
        out.push(p);
    }
    Ok(Traffic { newest_at: (newest > 0).then_some(newest), periods: out })
}

/// Runs [`query`] through the configured usage source.
pub(crate) fn collect(ch: &Clickhouse, ssh: Option<&UsageSsh>, round: &SshRound, now: u64) -> Result<Traffic> {
    let sql = query(ch, now)?;
    let out = match ssh {
        Some(u) => u.run(&sql, round)?,
        None => activity::run_local(ch, &sql, round.timeout)?,
    };
    parse(&out, now)
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/cliproxy", get(traffic))
}

/// The cached snapshot; never contacts ClickHouse. 404 when no usage source is configured.
async fn traffic(State(s): State<AppState>) -> Result<Json<Source<Traffic>>, ApiError> {
    let m = &s.monitor;
    if m.settings.usage_source().is_none() {
        return Err(ApiError::not_found("CLIProxy traffic is not configured"));
    }
    let entry = m.cache.read().unwrap_or_else(|e| e.into_inner()).cliproxy.clone();
    Ok(Json(Source { stale: entry.stale(now(), m.settings.max_age()), entry }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_765_600_000; // 2025-12-13 04:26:40 UTC

    #[test]
    fn query_reads_a_fixed_safe_column_set() {
        let q = query(&Clickhouse::default(), NOW).unwrap();
        assert_eq!(q.matches("FORMAT JSONEachRow;").count(), PERIODS.len() * 5);
        assert_eq!(q.matches("count(sl_price) AS priced").count(), PERIODS.len() * 3);
        // Sent on stdin. Stay below ClickHouse's default 256 KiB max_query_size even as one script.
        assert!(q.len() < 256 * 1024, "traffic query is {} bytes", q.len());
        // Every statement aggregates: no request row leaves ClickHouse.
        for stmt in q.lines() {
            assert!(stmt.contains("count()"), "{stmt}");
        }
        for banned in [
            "auth_",
            "client_ip",
            "user_agent",
            "session_id",
            "conv_key",
            "url",
            "file_name",
            "endpoint",
            "body",
            "response_text",
            "reasoning_text",
            "tool_calls",
            "attempt_",
            "retry",
            "usage_json",
            "upstream_model",
            "headers",
        ] {
            assert!(!q.contains(banned), "query mentions {banned}");
        }
        // Every grouped or listed statement is bounded.
        for stmt in q.lines().filter(|s| s.contains("GROUP BY") || s.contains("ORDER BY")) {
            assert!(stmt.contains(" LIMIT "), "{stmt}");
        }
        let (from, to) = window(24, 3600, NOW);
        assert_eq!((to - from, to % 3600, to > NOW), (86_400, 0, true));
        assert!(q.contains(&format!("ts >= toDateTime({from}) AND ts < toDateTime({to})")));
        let bad = Clickhouse { time_column: "ts) OR (1".into(), ..Clickhouse::default() };
        assert!(query(&bad, NOW).is_err());
    }

    fn summary(p: &str, r: u64, newest: u64) -> String {
        format!(
            r#"{{"k":"s","p":"{p}","r":"{r}","ok":"{}","f":"2","nr":"1","tin":"10","tout":"20","tcr":"300","tcw":"4","trs":"5","priced":"0","units":"0","models":"3","providers":"2","oldest":{},"newest":{newest},"ttfb50":812.5,"ttfb95":null,"dur50":9000,"dur95":31000}}"#,
            r.saturating_sub(3),
            if r > 0 { NOW - 80_000 } else { 0 },
        )
    }

    fn rows() -> String {
        let (from24, _) = window(24, 3600, NOW);
        let (from7, _) = window(28, 21_600, NOW);
        [
            summary("24h", 40, NOW - 120),
            summary("7d", 400, NOW - 120),
            summary("30d", 4000, NOW - 120),
            summary("90d", 0, 0),
            r#"{"k":"m","p":"24h","grp":"claude-opus-5-5","r":"30","f":"1","nr":"1","tin":"1","tout":"2","tcr":"3","tcw":"0","trs":"1","priced":"20","units":"12300000000","ttfb50":700,"peer":"claude","peers":"2"}"#.into(),
            r#"{"k":"v","p":"24h","grp":"","r":"30","f":"1","nr":"0","tin":"1","tout":"2","tcr":"3","tcw":"0","trs":"1","priced":"0","units":"0","ttfb50":null,"peer":"bad\u0007model\nname","peers":"1"}"#.into(),
            format!(r#"{{"k":"b","p":"24h","bucket":{from24},"named":1,"grp":"claude-opus-5-5","r":"7","f":"1","tin":"1","tout":"2","tcr":"3","tcw":"4","trs":"0"}}"#),
            format!(r#"{{"k":"b","p":"24h","bucket":{},"named":0,"grp":"","r":"3","f":"0","tin":"0","tout":"1","tcr":"0","tcw":"0","trs":"0"}}"#, from24 + 23 * 3600),
            format!(r#"{{"k":"b","p":"24h","bucket":{},"named":true,"grp":"gpt-6.1","r":"9","f":"2","tin":"0","tout":"0","tcr":"0","tcw":"0","trs":"0"}}"#, from24 + 3600),
            // Outside the window: ignored.
            format!(r#"{{"k":"b","p":"7d","bucket":{},"named":1,"grp":"x","r":"9","f":"0","tin":"0","tout":"0","tcr":"0","tcw":"0","trs":"0"}}"#, from7 - 21_600),
            r#"{"k":"c","p":"24h","code":429,"n":"2"}"#.into(),
        ]
        .join("\n")
    }

    #[test]
    fn parse_builds_periods_series_and_groups() {
        let t = parse(&rows(), NOW).unwrap();
        assert_eq!(t.newest_at, Some(NOW - 120));
        let day = &t.periods[0];
        assert_eq!((day.key.as_str(), day.requests, day.ok, day.failures, day.no_response), ("24h", 40, 37, 2, 1));
        assert_eq!(day.tokens, Tokens { input: 10, output: 20, cache_read: 300, cache_write: 4, reasoning: 5 });
        assert_eq!(day.latency.ttfb_p50_ms, Some(812.5));
        assert_eq!(day.latency.ttfb_p95_ms, None);
        assert_eq!(day.oldest_at, Some(NOW - 80_000));
        let (m, v) = (&day.top_models[0], &day.top_providers[0]);
        assert_eq!(m.cost, Cost { estimated_usd: Some(1.23), priced_requests: 20 });
        assert_eq!(v.cost, Cost::default());
        // Independent aggregates, never summed across dimensions.
        assert_eq!(day.cost, Cost::default());
        assert_eq!((m.peer.as_str(), m.peers, m.no_response), ("claude", 2, 1));
        assert_eq!((v.name.as_str(), v.peer.as_str()), ("unknown", "bad_model_name"));
        assert_eq!(day.statuses, vec![StatusCount { status: 429, count: 2 }]);
        // Named series sorted by requests, the remainder last.
        let names: Vec<_> = day.series.iter().map(|s| s.model.as_deref()).collect();
        assert_eq!(names, vec![Some("gpt-6.1"), Some("claude-opus-5-5"), None]);
        assert_eq!(day.series[0].requests.len(), 24);
        assert_eq!((day.series[0].requests[1], day.series[0].failures[1]), (9, 2));
        assert_eq!((day.series[1].requests[0], day.series[1].cache_write[0]), (7, 4));
        assert_eq!(day.series[2].requests[23], 3);
        assert!(t.periods[1].series.is_empty());
        let quarter = &t.periods[3];
        assert_eq!((quarter.key.as_str(), quarter.buckets, quarter.requests, quarter.oldest_at), ("90d", 90, 0, None));
    }

    #[test]
    fn cost_distinguishes_free_from_unknown_and_validates_units() {
        use serde_json::json;

        assert_eq!(cost(&json!({"priced":"0","units":"0"}), 1).unwrap(), Cost::default());
        assert_eq!(
            cost(&json!({"priced":"1","units":"0"}), 1).unwrap(),
            Cost { estimated_usd: Some(0.), priced_requests: 1 }
        );
        assert_eq!(cost(&json!({"priced":1,"units":42}), 1).unwrap().estimated_usd, Some(0.0000000042));
        assert!(cost(&json!({"priced":0,"units":1}), 1).is_err());
        assert!(cost(&json!({"priced":2,"units":0}), 1).is_err());
        assert!(cost(&json!({"priced":1,"units":"18446744073709551616"}), 1).is_err());
    }

    #[test]
    fn parse_rejects_bad_or_incomplete_output() {
        let good = rows();
        assert!(parse(&good.replace(r#""p":"30d""#, r#""p":"1y""#), NOW).is_err());
        assert!(parse(&good.replace(r#""k":"c""#, r#""k":"q""#), NOW).is_err());
        assert!(parse(&good.replace(r#""n":"2""#, r#""n":"-2""#), NOW).is_err());
        assert!(parse(&good.replace(r#""code":429"#, r#""code":70000"#), NOW).is_err());
        assert!(parse(&good.replace(r#""priced":"20""#, r#""priced":"31""#), NOW).is_err());
        assert!(parse(&good.replace(r#""units":"0""#, r#""units":"-1""#), NOW).is_err());
        let no_summary: Vec<&str> = good.lines().filter(|l| !l.contains(r#""p":"7d","r""#)).collect();
        assert!(parse(&no_summary.join("\n"), NOW).is_err());
        let flood =
            format!("{good}\n{}", format!("{}\n", r#"{"k":"c","p":"24h","code":500,"n":"1"}"#).repeat(MAX_ROWS));
        assert!(parse(&flood, NOW).is_err());
        let err = parse("{\"k\":\"s\",\"p\":\"24h\",\"r\":\"sk-SECRET\"}", NOW).unwrap_err();
        assert!(!format!("{err:#}").contains("SECRET"));
    }
}
