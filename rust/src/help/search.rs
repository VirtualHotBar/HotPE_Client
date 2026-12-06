use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup},
};
use serde::Deserialize;

const INDEX_JSON: &str = include_str!("../../help/search-index.json");
// VitePress's field order is title, ancestor titles, then text.
const FIELD_BOOSTS: [f64; 3] = [4.0, 1.0, 2.0];
const RESULT_LIMIT: usize = 16;

static INDEX: LazyLock<SearchIndex> = LazyLock::new(SearchIndex::from_embedded);

pub(super) fn ranked_search(query: &str) -> Vec<(String, Vec<String>)> {
    INDEX.search(query)
}

fn is_separator(character: char) -> bool {
    // MiniSearch's default tokenizer splits on CR, LF and Unicode Z/P categories.
    let category = CodePointMapData::<GeneralCategory>::new().get(character);
    matches!(character, '\n' | '\r')
        || GeneralCategoryGroup::Separator.contains(category)
        || GeneralCategoryGroup::Punctuation.contains(category)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SerializedIndex {
    serialization_version: u32,
    document_count: usize,
    document_ids: BTreeMap<usize, String>,
    field_length: BTreeMap<usize, [f64; 3]>,
    average_field_length: [f64; 3],
    stored_fields: BTreeMap<usize, StoredTitle>,
    index: Vec<(String, FieldFrequencies)>,
}

type FieldFrequencies = BTreeMap<usize, BTreeMap<usize, f64>>;

#[derive(Deserialize)]
struct StoredTitle {
    title: String,
    titles: Vec<String>,
}

struct SearchIndex {
    documents: Vec<(String, Vec<String>)>,
    terms: Vec<IndexTerm>,
}

struct IndexTerm {
    units: Vec<u16>,
    postings: Vec<Posting>,
}

struct Posting {
    document: usize,
    field_boost: f64,
    bm25: f64,
}

#[derive(Clone, Default)]
struct SearchScore {
    score: f64,
    query_terms: usize,
}

impl SearchIndex {
    fn from_embedded() -> Self {
        let mut index: SerializedIndex =
            serde_json::from_str(INDEX_JSON).expect("pinned VitePress search index");
        assert_eq!(index.serialization_version, 2);
        let documents = (0..index.document_count)
            .map(|id| {
                let reference = index.document_ids.remove(&id).expect("search result ID");
                let StoredTitle { title, mut titles } = index
                    .stored_fields
                    .remove(&id)
                    .expect("search result title");
                titles.push(title);
                (reference, titles)
            })
            .collect();
        let terms = index
            .index
            .into_iter()
            .map(|(term, fields)| {
                let mut postings = Vec::new();
                for (field, field_boost) in FIELD_BOOSTS.into_iter().enumerate() {
                    let Some(frequencies) = fields.get(&field) else {
                        continue;
                    };
                    for (&document, &frequency) in frequencies {
                        let score = bm25(
                            frequency,
                            frequencies.len() as f64,
                            index.document_count as f64,
                            index.field_length[&document][field],
                            index.average_field_length[field],
                        );
                        postings.push(Posting {
                            document,
                            field_boost,
                            bm25: score,
                        });
                    }
                }
                IndexTerm {
                    units: term.encode_utf16().collect(),
                    postings,
                }
            })
            .collect();
        Self { documents, terms }
    }

    fn search(&self, query: &str) -> Vec<(String, Vec<String>)> {
        let mut seen_tokens = HashSet::new();
        let mut scores = vec![SearchScore::default(); self.documents.len()];
        let mut matched_documents = Vec::new();

        for token in query.split(is_separator).filter(|token| !token.is_empty()) {
            let token = token.to_lowercase();
            let units = token.encode_utf16().collect::<Vec<_>>();
            let new_token = seen_tokens.insert(token);
            let mut token_scores = vec![0.0; self.documents.len()];
            let mut token_matches = Vec::new();
            self.score_token(&units, &mut token_scores, &mut token_matches);

            // MiniSearch combines tokens with OR. Repeated terms still add to the
            // score, but only distinct matched query terms multiply the final score.
            for document in token_matches {
                let score = &mut scores[document];
                if score.query_terms == 0 {
                    matched_documents.push(document);
                }
                score.score += token_scores[document];
                score.query_terms += usize::from(new_token);
            }
        }

        let rank = |document: usize| scores[document].score * scores[document].query_terms as f64;
        // Stable sort preserves MiniSearch's order of first encounter for ties.
        matched_documents.sort_by(|&left, &right| rank(right).total_cmp(&rank(left)));
        matched_documents.truncate(RESULT_LIMIT);
        matched_documents
            .into_iter()
            .map(|document| self.documents[document].clone())
            .collect()
    }

    fn score_token(&self, token: &[u16], scores: &mut [f64], matches: &mut Vec<usize>) {
        if let Some(term) = self.terms.iter().find(|term| term.units == token) {
            term.add_scores(1.0, scores, matches);
        }

        // The pinned serialized term order is the order of the restored radix
        // tree's forward traversal. MiniSearch visits prefixes in reverse order.
        for term in self.terms.iter().rev() {
            if term.units.len() > token.len() && term.units.starts_with(token) {
                let term_len = term.units.len() as f64;
                let extra = (term.units.len() - token.len()) as f64;
                let weight = 0.375 * term_len / (term_len + 0.3 * extra);
                term.add_scores(weight, scores, matches);
            }
        }

        let budget = ((token.len() as f64 * 0.2).round() as usize).min(6);
        if budget == 0 {
            return;
        }
        for term in &self.terms {
            if term.units.starts_with(token) {
                continue;
            }
            if let Some(distance) = edit_distance(token, &term.units, budget) {
                let term_len = term.units.len() as f64;
                let weight = 0.45 * term_len / (term_len + distance as f64);
                term.add_scores(weight, scores, matches);
            }
        }
    }
}

impl IndexTerm {
    fn add_scores(&self, match_weight: f64, scores: &mut [f64], matches: &mut Vec<usize>) {
        for Posting {
            document,
            field_boost,
            bm25,
        } in &self.postings
        {
            let score = &mut scores[*document];
            if *score == 0.0 {
                matches.push(*document);
            }
            *score += match_weight * field_boost * bm25;
        }
    }
}

fn bm25(frequency: f64, field_documents: f64, documents: f64, length: f64, average: f64) -> f64 {
    const K: f64 = 1.2;
    const B: f64 = 0.7;
    const D: f64 = 0.5;
    (1.0 + (documents - field_documents + 0.5) / (field_documents + 0.5)).ln()
        * (D + frequency * (K + 1.0) / (frequency + K * (1.0 - B + B * length / average)))
}

// The legacy distance uses JavaScript UTF-16 string units and plain Levenshtein.
fn edit_distance(left: &[u16], right: &[u16], budget: usize) -> Option<usize> {
    if left.len().abs_diff(right.len()) > budget {
        return None;
    }

    let mut row = (0..=left.len()).collect::<Vec<_>>();
    for (index, right_unit) in right.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        let mut minimum = row[0];
        for (column, left_unit) in left.iter().enumerate() {
            let above = row[column + 1];
            let distance = (diagonal + usize::from(left_unit != right_unit))
                .min(above + 1)
                .min(row[column] + 1);
            row[column + 1] = distance;
            minimum = minimum.min(distance);
            diagonal = above;
        }
        if minimum > budget {
            return None;
        }
    }
    (row[left.len()] <= budget).then_some(row[left.len()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Oracle {
        cases: Vec<SearchCase>,
    }

    #[derive(Deserialize)]
    struct SearchCase {
        query: String,
        ids: Vec<String>,
    }

    #[test]
    fn matches_pinned_vitepress_search_order() {
        let oracle: Oracle = serde_json::from_str(include_str!("../../help/search-oracle.json"))
            .expect("pinned VitePress search oracle");
        assert!(oracle.cases.len() >= 750);
        for SearchCase { query, ids } in oracle.cases {
            let ranked = ranked_search(&query);
            assert_eq!(
                ranked.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
                ids,
                "VitePress search for {query:?}"
            );
        }
    }

    #[test]
    fn includes_ancestor_titles_before_the_result_heading() {
        assert_eq!(
            ranked_search("内容").first(),
            Some(&(
                "/cooperation/ComPE.html#内容".to_string(),
                vec!["ComPE".to_string(), "内容：".to_string()]
            ))
        );
    }
}
