//! Sequential stride detector for non-blocking cold-page prefetch hints.

/// Tracks recent page accesses and predicts up to `window` sequential follow-up pages.
#[derive(Debug)]
pub struct StridePrefetcher {
    last_page: Option<u64>,
    last_stride: i64,
    confidence: u8,
    window: usize,
}

impl StridePrefetcher {
    pub fn new(window: usize) -> Self {
        Self {
            last_page: None,
            last_stride: 1,
            confidence: 0,
            window,
        }
    }

    /// Records access to `page_id` and returns candidate pages to prefetch.
    pub fn observe(&mut self, page_id: u64) -> Vec<u64> {
        if self.window == 0 {
            return Vec::new();
        }
        let mut candidates = Vec::new();
        if let Some(prev) = self.last_page {
            if prev == page_id {
                return candidates;
            }
            let diff = page_id as i128 - prev as i128;
            if diff.abs() <= 16 && diff != 0 {
                let stride = diff as i64;
                if stride == self.last_stride {
                    self.confidence = self.confidence.saturating_add(1);
                } else {
                    self.last_stride = stride;
                    self.confidence = 1;
                }
                if self.confidence >= 2 {
                    for step in 1..=(self.window as i64) {
                        let next = page_id as i128 + (stride as i128) * (step as i128);
                        if next >= 0 {
                            candidates.push(next as u64);
                        }
                    }
                }
            } else {
                self.confidence = 0;
            }
        }
        self.last_page = Some(page_id);
        candidates
    }
}
