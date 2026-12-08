//! 应用内更新 API(进程内直调)。DTO 直接复用后端类型。

use purepan_backend::server::inproc;
use purepan_backend::update::{CheckResult, DownloadState, InstallOutcome};

use super::{ApiClient, ApiError};

impl ApiClient {
    pub async fn check_update(&self, current_version: String) -> Result<CheckResult, ApiError> {
        self.request(move |s| inproc::update::check(s, current_version))
            .await
    }

    pub async fn start_update_download(&self) -> Result<DownloadState, ApiError> {
        self.request(inproc::update::download).await
    }

    pub async fn update_download_progress(&self) -> Result<DownloadState, ApiError> {
        self.request(|_| async { inproc::update::progress() }).await
    }

    pub async fn cancel_update_download(&self) -> Result<DownloadState, ApiError> {
        self.request(|_| async { inproc::update::cancel() }).await
    }

    pub async fn install_update(&self) -> Result<InstallOutcome, ApiError> {
        self.request(|_| async { inproc::update::install() }).await
    }
}
