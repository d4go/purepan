//! 网盘直链的随机读取:通过 Range 请求按需拉取字节块,支持链接过期自动刷新。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use reqwest::header::{CONTENT_RANGE, COOKIE, RANGE, REFERER};
use reqwest::{Client, StatusCode};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, warn};

use crate::netdisk::NetdiskClient;

const RANGE_MAX_ATTEMPTS: usize = 5;

#[derive(Clone)]
pub struct MediaStream {
    inner: Arc<Inner>,
}

struct Inner {
    client: NetdiskClient,
    http: Client,
    cookie: String,
    path: String,
    size: AtomicU64,
    state: Mutex<UrlState>,
    refresh_lock: AsyncMutex<()>,
}

struct UrlState {
    urls: Vec<String>,
    active: usize,
    referer: Option<String>,
}

impl UrlState {
    fn new(urls: Vec<String>) -> Self {
        let usable: Vec<String> = urls
            .iter()
            .filter(|u| !u.starts_with("http://nb.cache") && !u.starts_with("https://nb.cache"))
            .cloned()
            .collect();
        let urls = if usable.is_empty() { urls } else { usable };
        Self {
            urls,
            active: 0,
            referer: None,
        }
    }

    fn current(&self) -> Option<(String, Option<String>, usize)> {
        let url = self.urls.get(self.active)?.clone();
        Some((url, self.referer.clone(), self.urls.len()))
    }

    fn advance(&mut self) -> bool {
        if self.active + 1 < self.urls.len() {
            self.active += 1;
            self.referer = None;
            true
        } else {
            false
        }
    }
}

enum RangeOutcome {
    Data(Vec<u8>),
    RetryUrl(String),
}

impl MediaStream {
    pub async fn open_client(client: NetdiskClient, path: &str, size: u64) -> Result<Self> {
        let urls = client
            .get_locate_download_url(path)
            .await
            .context("获取文件直链失败")?;
        if urls.is_empty() {
            bail!("未找到可用的文件直链");
        }
        let http = client.build_media_client().context("构建媒体客户端失败")?;
        let cookie = format!("BDUSS={}", client.bduss());
        debug!("媒体流已打开: path={}, 直链数={}", path, urls.len());
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                http,
                cookie,
                path: path.to_string(),
                size: AtomicU64::new(size),
                state: Mutex::new(UrlState::new(urls)),
                refresh_lock: AsyncMutex::new(()),
            }),
        })
    }

    pub fn path(&self) -> &str {
        &self.inner.path
    }

    pub fn size(&self) -> u64 {
        self.inner.size.load(Ordering::Relaxed)
    }

    /// 读取 [start, end_inclusive] 字节区间(闭区间),返回不超过该区间的内容。
    pub async fn range(&self, start: u64, end_inclusive: u64) -> Result<Vec<u8>> {
        let size = self.size();
        let end = if size > 0 {
            end_inclusive.min(size - 1)
        } else {
            end_inclusive
        };
        if start > end {
            return Ok(Vec::new());
        }
        let need = usize::try_from(end - start + 1).context("读取区间过大")?;

        let mut last_reason = String::from("未知错误");
        let mut refreshed = false;
        let mut attempts = 0usize;
        while attempts < RANGE_MAX_ATTEMPTS {
            attempts += 1;
            let Some((url, referer, url_count)) = self.current_url() else {
                bail!("没有可用的文件直链");
            };
            match self
                .try_range(&url, referer.as_deref(), start, end, need)
                .await
            {
                Ok(RangeOutcome::Data(bytes)) => return Ok(bytes),
                Ok(RangeOutcome::RetryUrl(reason)) => {
                    last_reason = reason;
                    let advanced = self.advance_url();
                    if !advanced || url_count <= 1 {
                        if refreshed {
                            break;
                        }
                        warn!(
                            "媒体流 Range 请求失败({}), 正在刷新直链: path={}",
                            last_reason, self.inner.path
                        );
                        self.refresh_urls().await?;
                        refreshed = true;
                    }
                }
                Err(e) => {
                    // 网络抖动:先试下一个链接,再刷新一次；仍失败则上报
                    last_reason = format!("{e:#}");
                    let advanced = self.advance_url();
                    if !advanced || url_count <= 1 {
                        if refreshed {
                            return Err(e);
                        }
                        self.refresh_urls().await.map_err(|refresh_err| {
                            anyhow!("Range 请求失败({e:#}), 刷新直链也失败: {refresh_err:#}")
                        })?;
                        refreshed = true;
                    }
                }
            }
        }
        bail!("读取文件区间失败: {last_reason}")
    }

    fn current_url(&self) -> Option<(String, Option<String>, usize)> {
        self.inner.state.lock().ok()?.current()
    }

    fn advance_url(&self) -> bool {
        match self.inner.state.lock() {
            Ok(mut state) => state.advance(),
            Err(_) => false,
        }
    }

    async fn refresh_urls(&self) -> Result<()> {
        let _guard = self.inner.refresh_lock.lock().await;
        let urls = self
            .inner
            .client
            .get_locate_download_url(&self.inner.path)
            .await
            .context("刷新文件直链失败")?;
        if urls.is_empty() {
            bail!("刷新后仍无可用直链");
        }
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| anyhow!("直链状态锁异常"))?;
        *state = UrlState::new(urls);
        Ok(())
    }

    async fn try_range(
        &self,
        url: &str,
        referer: Option<&str>,
        start: u64,
        end: u64,
        need: usize,
    ) -> Result<RangeOutcome> {
        let mut req = self
            .inner
            .http
            .get(url)
            .header(COOKIE, &self.inner.cookie)
            .header(RANGE, format!("bytes={start}-{end}"))
            .timeout(Duration::from_secs(45));
        if let Some(referer) = referer {
            req = req.header(REFERER, referer);
        }
        let resp = req.send().await.context("发送 Range 请求失败")?;
        let status = resp.status();
        let final_url = resp.url().to_string();

        if status == StatusCode::PARTIAL_CONTENT {
            self.record_redirect(url, &final_url);
            if let Some(cr) = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            {
                if let Some((range_part, total_part)) = cr.split_once('/') {
                    if let Some(actual_start) = range_part
                        .trim()
                        .strip_prefix("bytes ")
                        .and_then(|r| r.split('-').next())
                        .and_then(|s| s.trim().parse::<u64>().ok())
                    {
                        if actual_start != start {
                            bail!(
                                "Content-Range 起始位置不匹配: 期望 {}, 实际 {}",
                                start,
                                actual_start
                            );
                        }
                    }
                    if let Ok(total) = total_part.trim().parse::<u64>() {
                        if total > 0 {
                            self.inner.size.store(total, Ordering::Relaxed);
                        }
                    }
                }
            }
            let bytes = read_up_to(resp, need).await?;
            if bytes.is_empty() {
                bail!("Range 响应为空 (bytes={start}-{end})");
            }
            return Ok(RangeOutcome::Data(bytes));
        }

        if status == StatusCode::OK {
            if start != 0 {
                return Ok(RangeOutcome::RetryUrl(
                    "服务器忽略 Range 请求并返回 200".to_string(),
                ));
            }
            self.record_redirect(url, &final_url);
            let bytes = read_up_to(resp, need).await?;
            if bytes.is_empty() {
                bail!("文件响应为空");
            }
            return Ok(RangeOutcome::Data(bytes));
        }

        Ok(RangeOutcome::RetryUrl(format!("HTTP {}", status.as_u16())))
    }

    fn record_redirect(&self, requested: &str, final_url: &str) {
        if requested != final_url {
            if let Ok(mut state) = self.inner.state.lock() {
                if state.referer.is_none() {
                    state.referer = Some(requested.to_string());
                }
            }
        }
    }
}

async fn read_up_to(resp: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(4 * 1024 * 1024));
    let mut stream = resp.bytes_stream();
    while out.len() < limit {
        match stream.next().await {
            Some(Ok(chunk)) => {
                let remain = limit - out.len();
                let take = remain.min(chunk.len());
                out.extend_from_slice(&chunk[..take]);
            }
            Some(Err(e)) => return Err(e).context("读取 Range 响应流失败"),
            None => break,
        }
    }
    Ok(out)
}
