//! Bounded cache of extracted page content (text plus image count).
//!
//! Agents typically run `search_pdf` and then `read_pdf` on the same document.
//! Extraction is the expensive part of both calls, so page content is cached
//! and shared. Bound both UTF-8 payload bytes and key count (including empty
//! pages, which still cost a key).
//!
//! Keys include the file size and modification time, so editing a PDF
//! invalidates its entries without any explicit flush.

use std::sync::Arc;

use lru::LruCache;

/// Identity of an on-disk document plus the page index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PageKey {
    /// Canonical path, as reported to the caller.
    pub path: String,
    /// File size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (0 when unknown).
    pub modified_ns: u128,
    /// Zero-based page index.
    pub page: usize,
}

impl PageKey {
    /// Builds a key for one page of a document revision.
    pub fn new(doc: &DocRevision, page: usize) -> Self {
        Self {
            path: doc.path.clone(),
            size: doc.size,
            modified_ns: doc.modified_ns,
            page,
        }
    }
}

/// The revision of a document currently being read.
#[derive(Debug, Clone)]
pub struct DocRevision {
    /// Canonical path.
    pub path: String,
    /// File size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch.
    pub modified_ns: u128,
}

/// Extracted content of one page.
#[derive(Debug, Clone)]
pub struct PageContent {
    /// Normalised page text.
    pub text: Arc<str>,
    /// Image objects at least `DEFAULT_MIN_IMAGE_SIDE` pixels on each side.
    pub images: usize,
}

impl PageContent {
    /// Builds page content from text and an image count.
    pub fn new(text: &str, images: usize) -> Self {
        Self {
            text: Arc::from(text),
            images,
        }
    }

    /// Bytes charged against the cache capacity.
    fn weight(&self) -> usize {
        self.text.len() + std::mem::size_of::<usize>()
    }
}

/// Maximum number of cached pages regardless of their size.
const MAX_CACHED_PAGES: usize = 4096;

/// Byte- and entry-bounded LRU cache of page content.
pub struct PageCache {
    lru: LruCache<PageKey, PageContent>,
    bytes: usize,
    capacity_bytes: usize,
    hits: u64,
    misses: u64,
}

impl PageCache {
    /// Creates a cache holding at most `capacity_bytes` bytes.
    ///
    /// A capacity of zero disables caching.
    pub fn new(capacity_bytes: usize) -> Self {
        Self {
            lru: LruCache::new(std::num::NonZeroUsize::new(MAX_CACHED_PAGES).expect("non-zero")),
            bytes: 0,
            capacity_bytes,
            hits: 0,
            misses: 0,
        }
    }

    /// Returns cached content for `key`, if present.
    pub fn get(&mut self, key: &PageKey) -> Option<PageContent> {
        if self.capacity_bytes == 0 {
            return None;
        }
        match self.lru.get(key) {
            Some(content) => {
                self.hits += 1;
                Some(content.clone())
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// Stores content for `key`, evicting least-recently-used pages as needed.
    ///
    /// A single page larger than the whole capacity is not stored: caching it
    /// would evict everything else and immediately be evicted itself.
    pub fn insert(&mut self, key: PageKey, content: PageContent) {
        if self.capacity_bytes == 0 {
            return;
        }
        let weight = content.weight();
        if weight > self.capacity_bytes {
            return;
        }
        // `push` returns either the replaced value for the same key or the
        // entry evicted by the page-count cap; both stop counting.
        if let Some((_, previous)) = self.lru.push(key, content) {
            self.bytes = self.bytes.saturating_sub(previous.weight());
        }
        self.bytes += weight;
        while self.bytes > self.capacity_bytes {
            match self.lru.pop_lru() {
                Some((_, evicted)) => {
                    self.bytes = self.bytes.saturating_sub(evicted.weight());
                }
                None => break,
            }
        }
    }

    /// Number of cached pages.
    pub fn len(&self) -> usize {
        self.lru.len()
    }

    /// True when nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.lru.is_empty()
    }

    /// Retained UTF-8 payload bytes (excludes map overhead).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Cache hits since start-up.
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Cache misses since start-up.
    pub fn misses(&self) -> u64 {
        self.misses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Per-entry overhead charged on top of the text bytes.
    const OVERHEAD: usize = std::mem::size_of::<usize>();

    fn revision(path: &str, size: u64) -> DocRevision {
        DocRevision {
            path: path.to_string(),
            size,
            modified_ns: 1,
        }
    }

    fn content(text: &str) -> PageContent {
        PageContent::new(text, 0)
    }

    #[test]
    fn returns_stored_pages_with_their_image_count() {
        let mut cache = PageCache::new(100);
        let doc = revision("/a.pdf", 10);
        let key = PageKey::new(&doc, 0);
        cache.insert(key.clone(), PageContent::new("hello", 2));
        let cached = cache.get(&key).expect("cached page");
        assert_eq!(&*cached.text, "hello");
        assert_eq!(cached.images, 2);
        assert_eq!(cache.hits(), 1);
    }

    #[test]
    fn different_revisions_do_not_collide() {
        let mut cache = PageCache::new(100);
        let first = PageKey::new(&revision("/a.pdf", 10), 0);
        let second = PageKey::new(&revision("/a.pdf", 11), 0);
        cache.insert(first, content("v1"));
        assert!(cache.get(&second).is_none());
    }

    #[test]
    fn evicts_until_under_the_byte_budget() {
        let capacity = 2 * (5 + OVERHEAD);
        let mut cache = PageCache::new(capacity);
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), content("12345"));
        cache.insert(PageKey::new(&doc, 1), content("67890"));
        assert_eq!(cache.bytes(), capacity);
        cache.insert(PageKey::new(&doc, 2), content("abcde"));
        assert!(cache.bytes() <= capacity);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&PageKey::new(&doc, 0)).is_none());
    }

    #[test]
    fn replacing_a_key_does_not_double_count() {
        let mut cache = PageCache::new(1024);
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), content("12345"));
        cache.insert(PageKey::new(&doc, 0), content("123"));
        assert_eq!(cache.bytes(), 3 + OVERHEAD);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn counts_multibyte_text_by_utf8_bytes() {
        let mut cache = PageCache::new(12 + OVERHEAD);
        let doc = revision("/cn.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), content("激光原理"));
        assert_eq!(cache.bytes(), 12 + OVERHEAD);
        assert!(cache.get(&PageKey::new(&doc, 0)).is_some());
    }

    #[test]
    fn empty_pages_cannot_grow_the_key_set_indefinitely() {
        let mut cache = PageCache::new(1024 * 1024);
        let doc = revision("/scan.pdf", 1);
        for page in 0..MAX_CACHED_PAGES + 4 {
            cache.insert(PageKey::new(&doc, page), content(""));
        }
        assert_eq!(cache.len(), MAX_CACHED_PAGES);
        assert_eq!(cache.bytes(), MAX_CACHED_PAGES * OVERHEAD);
    }

    #[test]
    fn oversized_pages_are_not_cached() {
        let mut cache = PageCache::new(4);
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), content("0123456789"));
        assert!(cache.is_empty());
    }

    #[test]
    fn zero_capacity_disables_caching() {
        let config = crate::config::Config {
            cache_size_mb: 0,
            ..Default::default()
        };
        let mut cache = PageCache::new(config.cache_capacity_bytes());
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), content("text"));
        assert!(cache.get(&PageKey::new(&doc, 0)).is_none());
    }
}
