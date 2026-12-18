//! Pure deterministic partitioning of indivisible required chunks into version-pinned pages.
use crate::model::{Chunk, ChunkRef};
use serde::{Deserialize, Serialize};

/// One structural page of required chunks bound to a pinned version digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageWindow {
    pub page_index: usize,
    pub total_pages: usize,
    pub pinned_version_digest: String,
    pub chunk_refs: Vec<ChunkRef>,
    pub page_cost: u64,
    pub budget_limit: u64,
}

/// Partition `required` chunks deterministically in `(section_rank, section, key)` order into
/// contiguous pages so each page stays within `budget_limit` whenever individual chunks fit.
/// If a single indivisible chunk alone exceeds `budget_limit`, it is placed on its own page so
/// no required chunk is ever silently dropped.
pub fn paginate_required_chunks<F>(
    required: &[Chunk],
    pinned_version_digest: &str,
    budget_limit: u64,
    cost_of: F,
) -> Vec<PageWindow>
where
    F: Fn(&[&Chunk]) -> u64,
{
    let mut ordered: Vec<&Chunk> = required.iter().collect();
    ordered.sort_by(|a, b| {
        a.section_rank
            .cmp(&b.section_rank)
            .then_with(|| a.section.cmp(&b.section))
            .then_with(|| a.key.cmp(&b.key))
    });

    if ordered.is_empty() {
        return vec![PageWindow {
            page_index: 0,
            total_pages: 1,
            pinned_version_digest: pinned_version_digest.to_owned(),
            chunk_refs: vec![],
            page_cost: cost_of(&[]),
            budget_limit,
        }];
    }

    let mut pages: Vec<(Vec<&Chunk>, u64)> = Vec::new();
    let mut current: Vec<&Chunk> = Vec::new();

    for chunk in ordered {
        if current.is_empty() {
            current.push(chunk);
            continue;
        }
        current.push(chunk);
        let candidate_cost = cost_of(&current);
        if candidate_cost <= budget_limit {
            continue;
        }
        let overflow = current.pop().expect("just pushed");
        let closed_cost = cost_of(&current);
        pages.push((current, closed_cost));
        current = vec![overflow];
    }

    if !current.is_empty() {
        let final_cost = cost_of(&current);
        pages.push((current, final_cost));
    }

    let total_pages = pages.len();
    pages
        .into_iter()
        .enumerate()
        .map(|(page_index, (chunks, page_cost))| PageWindow {
            page_index,
            total_pages,
            pinned_version_digest: pinned_version_digest.to_owned(),
            chunk_refs: chunks
                .into_iter()
                .map(|c| ChunkRef {
                    section: c.section.clone(),
                    key: c.key.clone(),
                })
                .collect(),
            page_cost,
            budget_limit,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ContextTier;

    fn mk_chunk(section: &str, rank: u16, key: &str, text: &str) -> Chunk {
        Chunk {
            key: key.into(),
            section: section.into(),
            section_rank: rank,
            encoding: "utf-8".into(),
            media: "text/plain".into(),
            text: text.into(),
            entities: vec![],
            cost: Some(text.len() as u64),
            tier: Some(ContextTier::Tier1HardConstraints),
            provenance: None,
        }
    }

    #[test]
    fn paginates_required_chunks_deterministically_without_dropping_any() {
        let chunks = vec![
            mk_chunk("rules", 3, "R-2", &"b".repeat(40)),
            mk_chunk("goal", 0, "G-1", &"a".repeat(40)),
            mk_chunk("rules", 3, "R-1", &"c".repeat(40)),
            mk_chunk("work", 1, "W-1", &"d".repeat(40)),
        ];
        let pages = paginate_required_chunks(&chunks, "sha256:pin", 90, |slice| {
            slice.iter().map(|c| c.text.len() as u64).sum()
        });
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].page_index, 0);
        assert_eq!(pages[0].total_pages, 2);
        assert_eq!(pages[0].chunk_refs.len(), 2);
        assert_eq!(pages[0].chunk_refs[0].key, "G-1");
        assert_eq!(pages[0].chunk_refs[1].key, "W-1");
        assert_eq!(pages[1].page_index, 1);
        assert_eq!(pages[1].chunk_refs.len(), 2);
        assert_eq!(pages[1].chunk_refs[0].key, "R-1");
        assert_eq!(pages[1].chunk_refs[1].key, "R-2");
    }
}
