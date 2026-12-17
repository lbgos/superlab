//! Standard token list prices for exact requested model IDs. No account, subscription,
//! tool fees, speed tier or cache TTL is available in the traffic aggregates. Use the
//! default write TTL and the same reference prices across the four windows.

use super::Clickhouse;

// USD per million tokens: model IDs, prompt tokens above which the tier applies
// (0 = base), uncached input, output, cache read, cache write. Higher tiers first.
type Rate = (&'static [&'static str], u32, f64, f64, f64, Option<f64>);
const RATES: &[Rate] = &[
    // LiteLLM model_prices_and_context_window.json, standard rates, 2026-12-13.
    // https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json
    (&["claude-fable-5-2"], 0, 8., 40., 0.2, Some(10.)),
    (&["claude-fable-5-1"], 0, 10., 50., 0.25, Some(12.5)),
    (&["claude-fable-5"], 0, 10., 50., 1., Some(12.5)),
    (&["claude-opus-5-5"], 0, 4., 20., 0.2, Some(5.)),
    (&["claude-opus-5", "claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6"], 0, 5., 25., 0.5, Some(6.25)),
    (&["claude-sonnet-5-5"], 0, 2., 10., 0.1, Some(2.5)),
    (&["claude-sonnet-5"], 0, 2., 10., 0.2, Some(2.5)),
    (&["claude-sonnet-4-6"], 0, 3., 15., 0.3, Some(3.75)),
    (&["claude-haiku-5-5"], 100_000, 0.5, 2.5, 0.05, Some(0.625)),
    (&["claude-haiku-5-5"], 0, 0.1, 0.5, 0.01, Some(0.125)),
    (&["claude-haiku-4-5"], 0, 1., 5., 0.1, Some(1.25)),
    (&["gpt-6.3-astra", "gpt-6.2-astra"], 272_000, 16., 60., 0.8, Some(20.)),
    (&["gpt-6.3-astra", "gpt-6.2-astra"], 0, 8., 40., 0.4, Some(10.)),
    (&["gpt-6-astra"], 272_000, 20., 75., 2., Some(25.)),
    (&["gpt-6-astra"], 0, 10., 50., 1., Some(12.5)),
    (&["gpt-6.2-sol", "gpt-6.1-sol"], 272_000, 4., 15., 0.2, Some(5.)),
    (&["gpt-6.2-sol", "gpt-6.1-sol"], 0, 2., 10., 0.1, Some(2.5)),
    (&["gpt-6-sol"], 272_000, 4., 15., 0.4, Some(5.)),
    (&["gpt-6-sol"], 0, 2., 10., 0.2, Some(2.5)),
    (&["gpt-6.1-terra"], 272_000, 2., 7.5, 0.1, Some(2.5)),
    (&["gpt-6.1-terra"], 0, 1., 5., 0.05, Some(1.25)),
    (&["gpt-6-luna"], 272_000, 0.2, 0.75, 0.02, Some(0.25)),
    (&["gpt-6-luna"], 0, 0.1, 0.5, 0.01, Some(0.125)),
    (&["gpt-5.5"], 272_000, 10., 45., 1., None),
    (&["gpt-5.5"], 0, 5., 30., 0.5, None),
    (&["gpt-5.4"], 272_000, 5., 22.5, 0.5, None),
    (&["gpt-5.4"], 0, 2.5, 15., 0.25, None),
    (&["gpt-5.4-mini"], 0, 0.75, 4.5, 0.075, None),
    (&["gpt-5.4-nano"], 0, 0.2, 1.25, 0.02, None),
    (&["gpt-5.3-codex", "gpt-5.2"], 0, 1.75, 14., 0.175, None),
    (&["glm-5.3", "zai/glm-5.3"], 0, 1.4, 4.4, 0.26, None),
    (&["glm-5.3-flash", "zai/glm-5.3-flash"], 0, 0.15, 0.5, 0.03, None),
    // OpenRouter https://openrouter.ai/api/v1/models
    // Pricing snapshots 2026-11-21 through 2026-12-12.
    (&["deepseek-v4.1-flash", "deepseek/deepseek-v4.1-flash"], 0, 0.14, 0.42, 0.0042, None),
    (&["qwen3.8-flash", "qwen/qwen3.8-flash"], 0, 0.15, 0.47, 0.016, None),
    (&["qwen4-35b-a3b", "qwen/qwen4-35b-a3b"], 0, 0.06, 0.36, 0.003, None),
    (&["qwen3.8-27b", "qwen/qwen3.8-27b"], 0, 0.035, 1.5, 0.0175, None),
    (&["inkling-2-mini", "thinkingmachines/inkling-2-mini"], 0, 0.1, 0.4, 0.02, None),
    (&["daisyrose-27b", "radixark/daisyrose-27b"], 0, 0.15, 1.875, 0.0375, None),
];

// Keep all four decimal places of the USD/M rates in integer sums.
const SCALE: f64 = 10_000.;
pub(super) const UNITS_PER_USD: f64 = SCALE * 1_000_000.;

/// Widen before multiplying. ClickHouse toUInt64 preserves NULLs, unlike a
/// non-nullable CAST. Negative counts are rejected by the price expression.
pub(super) fn with_price(ch: &Clickhouse) -> String {
    format!(
        "WITH toUInt64({}) AS sl_in, toUInt64({}) AS sl_out, toUInt64(cache_read_tokens) AS sl_read, \
         toUInt64(cache_write_tokens) AS sl_write, {} AS sl_price",
        ch.input_column,
        ch.output_column,
        expression(ch)
    )
}

/// Per-request expression for the existing aggregate queries. The shipper normalizes
/// input to exclude cache hits/writes and includes reasoning in output. Missing usage
/// is logged as all zeroes. NULL excludes the entire request from both count and sum.
fn expression(ch: &Clickhouse) -> String {
    let (m, i, o) = (&ch.model_column, &ch.input_column, &ch.output_column);
    let prompt = "sl_in + sl_read + sl_write";
    let mut sql = format!(
        "CASE WHEN {prompt} + sl_out = 0 OR reasoning_tokens > {o} OR {i} < 0 OR {o} < 0 \
         OR cache_read_tokens < 0 OR cache_write_tokens < 0 THEN NULL "
    );
    for &(names, above, input, output, read, write) in RATES {
        sql.push_str(&format!("WHEN {m} IN ('{}') ", names.join("','")));
        if above > 0 {
            sql.push_str(&format!("AND {prompt} > {above} "));
        }
        if write.is_none() {
            sql.push_str("AND cache_write_tokens = 0 ");
        }
        let units = |price: f64| (price * SCALE).round() as u64;
        sql.push_str(&format!(
            "THEN sl_in * {} + sl_out * {} + sl_read * {} + sl_write * {} ",
            units(input),
            units(output),
            units(read),
            units(write.unwrap_or_default()),
        ));
    }
    sql.push_str("ELSE NULL END");
    sql
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    // Run the actual CASE expression and aggregation on synthetic normalized rows.
    fn totals(rows: &str) -> (u64, u64) {
        let sql = format!(
            "WITH requests(requested_model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens)
             AS (VALUES {rows}), normalized AS (
              SELECT *, input_tokens AS sl_in, output_tokens AS sl_out, cache_read_tokens AS sl_read,
                     cache_write_tokens AS sl_write FROM requests
             )
             SELECT count(sl_price), coalesce(sum(sl_price), 0) FROM (SELECT {} AS sl_price FROM normalized)",
            expression(&Clickhouse::default())
        );
        Connection::open_in_memory().unwrap().query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap()
    }

    #[test]
    fn prices_disjoint_classes_and_skips_whole_unpriceable_requests() {
        // $4 + $20 + $0.20 + $5. Reasoning is already in the million output tokens.
        let rows = "('claude-opus-5-5',1000000,1000000,1000000,1000000,800000),
                    ('deepseek-v4.1-flash',0,0,1,0,0),
                    ('unknown',500,1000,0,0,0),
                    ('gpt-5.5',-1,1,100,0,0),
                    ('claude-opus-5-5',10,100,NULL,0,0),
                    ('gpt-5.5',2,1,0,0,3),
                    ('gpt-5.5',1000,500,300,1,100),
                    ('claude-opus-5-5',0,0,0,0,0)";
        assert_eq!(totals(rows), (2, 292_000_000_042));
        assert_eq!(totals("('gpt-6.3-astra-preview',10,10,10,10,0),('gpt-5.5',1,0,0,1,0)"), (0, 0));
    }

    #[test]
    fn chooses_prompt_tiers_per_request_including_cached_input() {
        let rows = "('gpt-6.3-astra',1,2,271999,0,1),
                    ('gpt-6.3-astra',1,2,271999,1,1)";
        let standard = 80_000 + 2 * 400_000 + 271_999 * 4_000;
        let long = 160_000 + 2 * 600_000 + 271_999 * 8_000 + 200_000;
        assert_eq!(totals(rows), (2, standard + long));
        assert_eq!(totals("('claude-haiku-5-5',100001,0,0,0,0)"), (1, 100_001 * 5_000));
    }
}
