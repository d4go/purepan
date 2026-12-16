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

/// 单次 Range 请求总超时:1MB 分块在正常网络下远低于此值,超时说明该连接/直链异常,换下一个
const RANGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 流式读取时连续无数据的空闲超时:防止 CDN 连接挂起拖住播放线程
const RANGE_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(4);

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

struct UrlEntry {
    url: String,
    referer: Option<String>,
}

struct UrlState {
    urls: Vec<UrlEntry>,
    cursor: usize,
}

impl UrlState {
    fn new(urls: Vec<String>) -> Self {
        let usable: Vec<String> = urls
            .iter()
            .filter(|u| !u.starts_with("http://nb.cache") && !u.starts_with("https://nb.cache"))
            .cloned()
            .collect();
        let urls = if usable.is_empty() { urls } else { usable };
        let entries = urls
            .into_iter()
            .map(|url| UrlEntry {
                url,
                referer: None,
            })
            .collect();
        Self {
            urls: entries,
            cursor: 0,
        }
    }

    /// 轮询下一条直链(多直链分摊连接,避免单节点限速/挂起拖住所有请求)
    fn pick(&mut self) -> Option<(String, Option<String>, usize)> {
        if self.urls.is_empty() {
            return None;
        }
        let idx = self.cursor % self.urls.len();
        self.cursor = self.cursor.wrapping_add(1);
        let entry = &self.urls[idx];
        Some((entry.url.clone(), entry.referer.clone(), self.urls.len()))
    }

    fn set_referer(&mut self, requested: &str, referer: String) {
        if let Some(entry) = self.urls.iter_mut().find(|e| e.url == requested) {
            if entry.referer.is_none() {
                entry.referer = Some(referer);
            }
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
        let mut attempts_since_refresh = 0usize;
        let mut total_attempts = 0usize;
        loop {
            total_attempts += 1;
            if total_attempts > 16 {
                break;
            }
            let Some((url, referer, url_count)) = self.pick_url() else {
                bail!("没有可用的文件直链");
            };
            let attempt_result = self
                .try_range(&url, referer.as_deref(), start, end, need)
                .await;
            if let Ok(RangeOutcome::Data(bytes)) = attempt_result {
                return Ok(bytes);
            }
            match attempt_result {
                Ok(RangeOutcome::RetryUrl(reason)) => last_reason = reason,
                Ok(RangeOutcome::Data(_)) => unreachable!(),
                Err(e) => last_reason = format!("{e:#}"),
            }
            attempts_since_refresh += 1;
            if attempts_since_refresh >= url_count.max(1) {
                if refreshed {
                    break;
                }
                warn!(
                    "媒体流 Range 请求失败({}), 正在刷新直链: path={}",
                    last_reason, self.inner.path
                );
                self.refresh_urls().await.map_err(|refresh_err| {
                    anyhow!("Range 请求失败({last_reason}), 刷新直链也失败: {refresh_err:#}")
                })?;
                refreshed = true;
                attempts_since_refresh = 0;
            }
        }
        bail!("读取文件区间失败: {last_reason}")
    }

    fn pick_url(&self) -> Option<(String, Option<String>, usize)> {
        self.inner.state.lock().ok()?.pick()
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
            .timeout(RANGE_REQUEST_TIMEOUT);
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
                state.set_referer(requested, requested.to_string());
            }
        }
    }
}

async fn read_up_to(resp: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(4 * 1024 * 1024));
    let mut stream = resp.bytes_stream();
    while out.len() < limit {
        match tokio::time::timeout(RANGE_READ_IDLE_TIMEOUT, stream.next()).await {
            Err(_) => bail!("读取 Range 响应超时(连续 {}s 无数据)", RANGE_READ_IDLE_TIMEOUT.as_secs()),
            Ok(Some(Ok(chunk))) => {
                let remain = limit - out.len();
                let take = remain.min(chunk.len());
                out.extend_from_slice(&chunk[..take]);
            }
            Ok(Some(Err(e))) => return Err(e).context("读取 Range 响应流失败"),
            Ok(None) => break,
        }
    }
    Ok(out)
}
