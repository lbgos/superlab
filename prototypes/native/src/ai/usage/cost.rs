use super::*;

#[derive(Deserialize, serde::Serialize)]
pub(super) struct Cost {
    estimated_usd: Option<f64>,
    priced_requests: u64,
}

impl Cost {
    fn amount(&self) -> Option<String> {
        let usd = self.estimated_usd?;
        if usd > 0. && usd < 0.01 {
            return Some("<$0.01".into());
        }
        let cents = (usd * 100.).round() as u64;
        Some(format!("${}.{:02}", full(cents / 100), cents % 100))
    }

    fn partial(&self, requests: u64) -> bool {
        self.estimated_usd.is_some() && self.priced_requests < requests
    }

    fn coverage(&self, requests: u64) -> String {
        format!("{} of {} {} priced", full(self.priced_requests), full(requests), crate::ui::units(requests, "request"))
    }
}

impl Period {
    pub(super) fn draw_cost(&self, p: &mut Page, w: i32, selected: Option<&Group>) {
        let requests = selected.map_or(self.counts.requests, |g| g.counts.requests);
        let cost = match selected {
            Some(g) => &g.cost,
            None => &self.cost,
        };
        let Some((cost, amount)) = cost.as_ref().and_then(|c| Some((c, c.amount()?))) else {
            p.text(p.x, p.y + 15, w, BODY, DIM, "API estimate unavailable");
            p.y += 22;
            return;
        };
        let y = p.y;
        let end = p.text(p.x, p.y + 15, w, BODY, WHITE, &amount);
        let end = p.text(end + 6, p.y + 15, w, BODY, SUB, "est. API cost");
        if cost.partial(requests) {
            let coverage = format!("{} priced", pct(cost.priced_requests, requests));
            let x = if end + 12 + p.c.measure(BODY, &coverage) > p.x + w {
                p.y += 20;
                p.x
            } else {
                end + 12
            };
            p.text(x, p.y + 15, w, BODY, WARN, &coverage);
        }
        let note = format!("{}\nList prices exclude subscriptions and discounts.", cost.coverage(requests));
        p.hints.push((Area { x: p.x, y, w, h: p.y - y + 22 }, note));
        p.y += 22;
    }
}

impl Group {
    pub(super) fn draw_cost(&self, p: &mut Page, area: Area) {
        let right = area.x + area.w;
        let requests = self.counts.requests;
        let cost = self.cost.as_ref();
        let amount = cost.and_then(Cost::amount);
        let partial = cost.filter(|c| c.partial(requests));
        if let Some(cost) = cost {
            p.hints.push((area, format!("Est. API cost · {}", cost.coverage(requests))));
        }
        let y = baseline(area.y, area.h, BODY);
        let value = amount.as_deref().unwrap_or("—");
        let size = (10..=BODY).rev().find(|size| p.c.measure(*size, value) <= area.w).unwrap_or(10);
        p.right(
            right,
            y - if partial.is_some() { 9 } else { 0 },
            area.w,
            size,
            if amount.is_some() { WHITE } else { DIM },
            value,
        );
        if let Some(cost) = partial {
            let coverage = format!("{} priced", pct(cost.priced_requests, requests));
            p.right(right, y + 9, area.w, 12, WARN, &coverage);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_unknown_estimates_are_distinct_from_free_requests() {
        let mut row = json!({
            "name":"model","peer":"provider","peers":1,"requests":4,"failures":0,"no_response":0,
            "tokens":{"input":100,"output":10,"cache_read":0,"cache_write":0,"reasoning":0}
        });
        let amount = |row: &Value| {
            let group: Group = serde_json::from_value(row.clone()).unwrap();
            group.cost.as_ref().and_then(Cost::amount)
        };
        assert_eq!(amount(&row), None);
        row["cost"] = Value::Null;
        assert_eq!(amount(&row), None);
        row["cost"] = json!({"estimated_usd":null,"priced_requests":0});
        assert_eq!(amount(&row), None);
        row["cost"] = json!({"estimated_usd":0,"priced_requests":4});
        assert_eq!(amount(&row).as_deref(), Some("$0.00"));
        row["cost"]["estimated_usd"] = json!(0.0008);
        assert_eq!(amount(&row).as_deref(), Some("<$0.01"));
    }

    #[test]
    fn period_and_groups_use_their_own_estimates_and_request_counts() {
        let mut group = json!({
            "name":"model","peer":"provider","peers":1,"requests":1000,"failures":1,"no_response":0,
            "tokens":{"input":1200,"output":300,"cache_read":0,"cache_write":0,"reasoning":0},
            "cost":{"estimated_usd":3.456,"priced_requests":1000}
        });
        let model = group.clone();
        group["name"] = json!("provider");
        group["peer"] = json!("model");
        group["requests"] = json!(1200);
        let period: Period = serde_json::from_value(json!({
            "key":"7d","from":0,"step_secs":21600,"buckets":28,"models":2,"providers":2,
            "ok":1499,"requests":1500,"failures":1,"no_response":0,"tokens":model["tokens"],
            "latency":{},"statuses":[],"series":[],"top_models":[model],"top_providers":[group],
            "cost":{"estimated_usd":5.25,"priced_requests":1300}
        }))
        .unwrap();
        let cost = period.cost.unwrap();
        assert_eq!(cost.amount().as_deref(), Some("$5.25"));
        assert!(cost.partial(period.counts.requests));
        assert_eq!(cost.coverage(period.counts.requests), "1,300 of 1,500 requests priced");
        let model = &period.top_models[0];
        let provider = &period.top_providers[0];
        assert_eq!(model.cost.as_ref().unwrap().amount().as_deref(), Some("$3.46"));
        assert!(!model.cost.as_ref().unwrap().partial(model.counts.requests));
        assert!(provider.cost.as_ref().unwrap().partial(provider.counts.requests));
    }
}
