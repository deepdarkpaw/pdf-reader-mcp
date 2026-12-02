//! Bounded cache of extracted page text.
//!
//! Agents typically run `search_pdf` and then `read_pdf` on the same document.
//! Extraction is the expensive part of both calls, so page text is cached and
//! shared. The cache is bounded by **characters** rather than entries: a
//! 3000-character English page and a 1000-character Chinese page cost
//! different memory, and a fixed entry count would let a CJK document blow the
//! budget.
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

/// Character-bounded LRU cache of page text.
pub struct PageCache {
    lru: LruCache<PageKey, Arc<str>>,
    characters: usize,
    capacity_characters: usize,
    hits: u64,
    misses: u64,
}

impl PageCache {
    /// Creates a cache holding at most `capacity_characters` characters.
    ///
    /// A capacity of zero disables caching.
    pub fn new(capacity_characters: usize) -> Self {
        Self {
            lru: LruCache::unbounded(),
            characters: 0,
            capacity_characters,
            hits: 0,
            misses: 0,
        }
    }

    /// Returns cached text for `key`, if present.
    pub fn get(&mut self, key: &PageKey) -> Option<Arc<str>> {
        if self.capacity_characters == 0 {
            return None;
        }
        match self.lru.get(key) {
            Some(text) => {
                self.hits += 1;
                Some(text.clone())
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// Stores text for `key`, evicting least-recently-used pages as needed.
    ///
    /// A single page larger than the whole capacity is not stored: caching it
    /// would evict everything else and immediately be evicted itself.
    pub fn insert(&mut self, key: PageKey, text: Arc<str>) {
        if self.capacity_characters == 0 {
            return;
        }
        let weight = text.chars().count();
        if weight > self.capacity_characters {
            return;
        }
        if let Some(previous) = self.lru.put(key, text) {
            self.characters = self.characters.saturating_sub(previous.chars().count());
        }
        self.characters += weight;
        while self.characters > self.capacity_characters {
            match self.lru.pop_lru() {
                Some((_, evicted)) => {
                    self.characters = self.characters.saturating_sub(evicted.chars().count());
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

    /// Characters currently held.
    pub fn characters(&self) -> usize {
        self.characters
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

    fn revision(path: &str, size: u64) -> DocRevision {
        DocRevision {
            path: path.to_string(),
            size,
            modified_ns: 1,
        }
    }

    #[test]
    fn returns_stored_pages() {
        let mut cache = PageCache::new(100);
        let doc = revision("/a.pdf", 10);
        let key = PageKey::new(&doc, 0);
        cache.insert(key.clone(), Arc::from("hello"));
        assert_eq!(cache.get(&key).as_deref(), Some("hello"));
        assert_eq!(cache.hits(), 1);
    }

    #[test]
    fn different_revisions_do_not_collide() {
        let mut cache = PageCache::new(100);
        let first = PageKey::new(&revision("/a.pdf", 10), 0);
        let second = PageKey::new(&revision("/a.pdf", 11), 0);
        cache.insert(first, Arc::from("v1"));
        assert!(cache.get(&second).is_none());
    }

    #[test]
    fn evicts_until_under_the_character_budget() {
        let mut cache = PageCache::new(10);
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), Arc::from("12345"));
        cache.insert(PageKey::new(&doc, 1), Arc::from("67890"));
        assert_eq!(cache.characters(), 10);
        cache.insert(PageKey::new(&doc, 2), Arc::from("abcde"));
        assert!(cache.characters() <= 10);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&PageKey::new(&doc, 0)).is_none());
    }

    #[test]
    fn counts_multibyte_text_by_characters() {
        let mut cache = PageCache::new(6);
        let doc = revision("/cn.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), Arc::from("激光原理"));
        assert_eq!(cache.characters(), 4);
        assert!(cache.get(&PageKey::new(&doc, 0)).is_some());
    }

    #[test]
    fn oversized_pages_are_not_cached() {
        let mut cache = PageCache::new(4);
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), Arc::from("0123456789"));
        assert!(cache.is_empty());
    }

    #[test]
    fn zero_capacity_disables_caching() {
        let mut cache = PageCache::new(0);
        let doc = revision("/a.pdf", 1);
        cache.insert(PageKey::new(&doc, 0), Arc::from("text"));
        assert!(cache.get(&PageKey::new(&doc, 0)).is_none());
    }
}
