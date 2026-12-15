//! 基于网盘 Range 流的随机读取源(带块缓存与顺序预取),实现 Symphonia 的 MediaSource。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use purepan_backend::media::MediaStream;
use symphonia::core::io::MediaSource;
use tokio::runtime::Handle;

const BLOCK_SIZE: u64 = 1024 * 1024;
const MAX_CACHED_BLOCKS: usize = 32;
const MAX_PENDING: usize = 4;
const PREFETCH_AHEAD: u64 = 2;

struct CacheInner {
    blocks: HashMap<u64, Arc<Vec<u8>>>,
    pending: HashSet<u64>,
    order: VecDeque<u64>,
}

pub(crate) struct BlockCache {
    inner: Mutex<CacheInner>,
    condvar: Condvar,
}

impl BlockCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                blocks: HashMap::new(),
                pending: HashSet::new(),
                order: VecDeque::new(),
            }),
            condvar: Condvar::new(),
        }
    }

    fn get(&self, idx: u64) -> Option<Arc<Vec<u8>>> {
        self.inner.lock().ok()?.blocks.get(&idx).cloned()
    }

    /// 等待其他任务完成该块;返回是否已在缓存中。
    fn wait_or_claim(&self, idx: u64, cancelled: &AtomicBool) -> io::Result<Option<Arc<Vec<u8>>>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("block cache poisoned"))?;
        loop {
            if let Some(block) = guard.blocks.get(&idx) {
                return Ok(Some(block.clone()));
            }
            if cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::other("playback cancelled"));
            }
            if guard.pending.contains(&idx) {
                let (next, _) = self
                    .condvar
                    .wait_timeout(guard, Duration::from_millis(200))
                    .map_err(|_| io::Error::other("block cache poisoned"))?;
                guard = next;
                continue;
            }
            guard.pending.insert(idx);
            return Ok(None);
        }
    }

    fn claim_prefetch(&self, idx: u64) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if guard.blocks.contains_key(&idx)
            || guard.pending.contains(&idx)
            || guard.pending.len() >= MAX_PENDING
        {
            return false;
        }
        guard.pending.insert(idx);
        true
    }

    fn insert(&self, idx: u64, data: Arc<Vec<u8>>) {
        if let Ok(mut guard) = self.inner.lock() {
            if !guard.blocks.contains_key(&idx) {
                guard.order.push_back(idx);
            }
            guard.blocks.insert(idx, data);
            while guard.blocks.len() > MAX_CACHED_BLOCKS {
                let Some(old) = guard.order.pop_front() else {
                    break;
                };
                if old != idx {
                    guard.blocks.remove(&old);
                }
            }
            guard.pending.remove(&idx);
            self.condvar.notify_all();
        }
    }

    fn release(&self, idx: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.pending.remove(&idx);
            self.condvar.notify_all();
        }
    }
}

pub struct RemoteMediaSource {
    stream: MediaStream,
    rt: Handle,
    len: u64,
    pos: u64,
    cache: Arc<BlockCache>,
    cancelled: Arc<AtomicBool>,
}

impl RemoteMediaSource {
    pub fn new(stream: MediaStream, rt: Handle, len: u64) -> Self {
        Self::with_cache(stream, rt, len, Arc::new(BlockCache::new()))
    }

    pub(crate) fn with_cache(
        stream: MediaStream,
        rt: Handle,
        len: u64,
        cache: Arc<BlockCache>,
    ) -> Self {
        let len = if len == 0 { stream.size() } else { len };
        Self {
            stream,
            rt,
            len,
            pos: 0,
            cache,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn cache(&self) -> Arc<BlockCache> {
        self.cache.clone()
    }

    fn block_count(&self) -> u64 {
        if self.len == 0 {
            0
        } else {
            self.len.div_ceil(BLOCK_SIZE)
        }
    }

    fn block_bounds(&self, idx: u64) -> Option<(u64, u64)> {
        let start = idx.checked_mul(BLOCK_SIZE)?;
        if start >= self.len {
            return None;
        }
        let end = (start + BLOCK_SIZE - 1).min(self.len - 1);
        Some((start, end))
    }

    fn get_block(&self, idx: u64) -> io::Result<Arc<Vec<u8>>> {
        if let Some(block) = self.cache.get(idx) {
            return Ok(block);
        }
        if let Some(block) = self.cache.wait_or_claim(idx, &self.cancelled)? {
            return Ok(block);
        }
        let result = self.fetch_block(idx);
        match result {
            Ok(data) => {
                let data = Arc::new(data);
                self.cache.insert(idx, data.clone());
                Ok(data)
            }
            Err(err) => {
                self.cache.release(idx);
                Err(err)
            }
        }
    }

    fn fetch_block(&self, idx: u64) -> io::Result<Vec<u8>> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::other("playback cancelled"));
        }
        let Some((start, end)) = self.block_bounds(idx) else {
            return Ok(Vec::new());
        };
        let expected = (end - start + 1) as usize;
        let data = self
            .rt
            .block_on(self.stream.range(start, end))
            .map_err(|e| io::Error::other(format!("range fetch failed: {e:#}")))?;
        if data.len() < expected {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "range short read block={} expected={} actual={}",
                    idx, expected, data.len()
                ),
            ));
        }
        Ok(data)
    }

    fn spawn_prefetch(&self, idx: u64) {
        if idx >= self.block_count() || self.cancelled.load(Ordering::Relaxed) {
            return;
        }
        if !self.cache.claim_prefetch(idx) {
            return;
        }
        let Some((start, end)) = self.block_bounds(idx) else {
            self.cache.release(idx);
            return;
        };
        let stream = self.stream.clone();
        let cache = self.cache.clone();
        let cancelled = self.cancelled.clone();
        let expected = (end - start + 1) as usize;
        self.rt.spawn(async move {
            if cancelled.load(Ordering::Relaxed) {
                cache.release(idx);
                return;
            }
            match stream.range(start, end).await {
                Ok(data) if data.len() >= expected => {
                    cache.insert(idx, Arc::new(data));
                }
                _ => cache.release(idx),
            }
        });
    }
}

impl Drop for RemoteMediaSource {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Read for RemoteMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let remaining = (self.len - self.pos).min(buf.len() as u64) as usize;
        let mut written = 0usize;
        while written < remaining {
            let idx = self.pos / BLOCK_SIZE;
            let offset = (self.pos % BLOCK_SIZE) as usize;
            let block = self.get_block(idx)?;
            if offset >= block.len() {
                break;
            }
            let take = (block.len() - offset).min(remaining - written);
            buf[written..written + take].copy_from_slice(&block[offset..offset + take]);
            written += take;
            self.pos += take as u64;
        }
        if written > 0 {
            let base = self.pos / BLOCK_SIZE;
            for ahead in 0..=PREFETCH_AHEAD {
                self.spawn_prefetch(base + ahead);
            }
        }
        Ok(written)
    }
}

impl Seek for RemoteMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(offset) => offset as i128,
            SeekFrom::End(offset) => self.len as i128 + offset as i128,
            SeekFrom::Current(offset) => self.pos as i128 + offset as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek to negative position",
            ));
        }
        self.pos = (target as u128).min(self.len as u128) as u64;
        Ok(self.pos)
    }
}

impl MediaSource for RemoteMediaSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}
