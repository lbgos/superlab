//! An opt-in recipe writes a JSON array of cumulative local model counters to
//! FORGE_MODEL_USAGE. Keep the original file open, never follow a path supplied
//! by the job, and publish only validated counters under the current lease.
use super::*;
use std::os::unix::fs::FileExt;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelUsage {
    pub model: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

pub(super) fn report(file: &fs::File) -> Option<String> {
    let mut bytes = [0; 4097];
    let n = file.read_at(&mut bytes, 0).ok()?;
    if n == 0 || n == bytes.len() {
        return None;
    }
    let rows: Vec<ModelUsage> = serde_json::from_slice(&bytes[..n]).ok()?;
    if rows.len() > 16
        || rows.iter().enumerate().any(|(i, row)| {
            !crate::local_models::name(&row.model)
                || rows[..i].iter().any(|prev| prev.model == row.model)
                || [row.input_tokens, row.output_tokens].into_iter().flatten().any(|v| v > 1 << 40)
        })
    {
        return None;
    }
    serde_json::to_string(&rows).ok()
}

impl Forge {
    pub(super) fn record_usage(&self, claim: &Claim, file: &fs::File) {
        // A partial write must not break a build or erase its previous reading.
        if let Some(usage) = report(file)
            && let Ok(db) = self.conn()
        {
            let _ = db.execute(
                "UPDATE forge_jobs SET model_usage=?1 WHERE id=?2 AND fence=?3
                 AND state='running' AND lease_until>?4 AND model_usage IS NOT ?1",
                params![usage, claim.id, claim.fence, self.now_ms()],
            );
        }
    }
}
