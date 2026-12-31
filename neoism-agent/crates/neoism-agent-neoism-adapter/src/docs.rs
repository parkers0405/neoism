use neoism_agent_service_api::{
    DocumentationPage, DocumentationPageSummary, DocumentationSearchHit,
    DocumentationService, ServiceError,
};

pub(crate) struct NeoismDocumentationService;

impl DocumentationService for NeoismDocumentationService {
    fn version(&self) -> Option<&str> {
        Some(neoism_product_docs::DOCS_VERSION)
    }

    fn list(&self) -> Result<Vec<DocumentationPageSummary>, ServiceError> {
        Ok(neoism_product_docs::BUNDLED_DOCS
            .iter()
            .map(|doc| DocumentationPageSummary {
                path: doc.path.to_string(),
                title: neoism_product_docs::title(doc).to_string(),
            })
            .collect())
    }

    fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<DocumentationSearchHit>, ServiceError> {
        let terms = query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let mut hits = neoism_product_docs::BUNDLED_DOCS
            .iter()
            .filter_map(|doc| {
                let title = neoism_product_docs::title(doc);
                let title_lower = title.to_lowercase();
                let body_lower = doc.body.to_lowercase();
                let score = terms
                    .iter()
                    .map(|term| {
                        usize::from(title_lower.contains(term)) * 10
                            + body_lower.matches(term).count()
                    })
                    .sum::<usize>();
                (score > 0).then(|| {
                    (
                        score,
                        DocumentationSearchHit {
                            path: doc.path.to_string(),
                            title: title.to_string(),
                            snippet: snippet(doc.body, &terms),
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        hits.sort_by(|left, right| right.0.cmp(&left.0));
        Ok(hits.into_iter().take(limit).map(|(_, hit)| hit).collect())
    }

    fn read(&self, path: &str) -> Result<DocumentationPage, ServiceError> {
        let normalized = path.trim().trim_start_matches('/');
        neoism_product_docs::bundled_doc(normalized)
            .map(page)
            .ok_or_else(|| {
                ServiceError::new(format!("unknown product documentation page {path}"))
            })
    }
}

fn page(doc: &neoism_product_docs::BundledDoc) -> DocumentationPage {
    DocumentationPage {
        path: doc.path.to_string(),
        title: neoism_product_docs::title(doc).to_string(),
        content: doc.body.to_string(),
    }
}

fn snippet(body: &str, terms: &[String]) -> String {
    body.lines()
        .find(|line| {
            let lower = line.to_lowercase();
            terms.iter().any(|term| lower.contains(term))
        })
        .unwrap_or_else(|| body.lines().next().unwrap_or_default())
        .trim()
        .chars()
        .take(240)
        .collect()
}
