//! 关于页：检查更新、下载/打开/安装更新包，以及页面渲染。从 settings/mod.rs 原样搬出（S8）。

use super::*;

/// About page state: update check and in-app installer download.
pub(super) struct UpdateState {
    /// In-flight update check guards against double clicks.
    checking: bool,
    /// (version, url, raw tag) of a newer release, when the last check found one.
    available: Option<(String, String, String)>,
    /// In-app installer download state, polled from a worker's progress channel.
    downloading: bool,
    /// 关窗时置位的取消标志，与下载 worker、轮询任务共享同一个 Arc：窗口
    /// 销毁后 UI 收不到进度，后台不该继续为已经消失的窗口干活。
    download_cancel: Arc<AtomicBool>,
    progress: Option<crate::update::DownloadProgress>,
    installer: Option<PathBuf>,
    /// 下载时已验证的 SHA-256；安装前用它在磁盘上复核一次文件未被替换。
    installer_hash: Option<[u8; 32]>,
}

impl UpdateState {
    pub(super) fn new() -> Self {
        Self {
            checking: false,
            available: None,
            downloading: false,
            download_cancel: Arc::new(AtomicBool::new(false)),
            progress: None,
            installer: None,
            installer_hash: None,
        }
    }

    /// The cancel flag shared with the download worker; the window's close
    /// handler sets it.
    pub(super) fn download_cancel(&self) -> Arc<AtomicBool> {
        self.download_cancel.clone()
    }
}

impl SettingsView {
    fn check_update(&mut self, cx: &mut Context<Self>) {
        if self.updater.checking {
            return;
        }
        self.updater.checking = true;
        self.ok("正在检查更新…");
        let task = cx.background_spawn(async move { crate::update::check_latest_or_none() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.updater.checking = false;
                match result {
                    Ok(Some(release))
                        if crate::update::is_newer(
                            &release.version,
                            crate::update::current_version(),
                        ) =>
                    {
                        view.ok(format!("发现新版本 v{}", release.version));
                        view.updater.available = Some((release.version, release.url, release.tag));
                    }
                    Ok(Some(_)) => {
                        view.updater.available = None;
                        view.ok("当前已是最新版本");
                    }
                    // GitHub 在仓库还没有任何 Release 时 /releases/latest 返回 404。
                    // 这不是网络故障，给用户一个可理解的提示而不是 HTTP 错误码。
                    Ok(None) => {
                        view.updater.available = None;
                        view.ok("暂无发布版本");
                    }
                    Err(e) => view.fail(format!("检查更新失败：{e}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_update_page(&mut self, cx: &mut Context<Self>) {
        let Some((_, url, _)) = &self.updater.available else {
            return;
        };
        if let Err(e) = crate::update::open_release_page(url) {
            self.fail(e.to_string());
            cx.notify();
        }
    }

    /// Streams the installer in-app instead of handing the URL to a browser.
    /// The downloader is blocking WinHTTP, so it runs on a dedicated thread and
    /// reports progress over a channel that the UI task drains every 150 ms.
    fn download_update(&mut self, cx: &mut Context<Self>) {
        if self.updater.downloading {
            return;
        }
        let Some((version, _, tag)) = self.updater.available.clone() else {
            return;
        };
        self.updater.downloading = true;
        self.updater.progress = None;
        self.updater.installer = None;
        self.updater.installer_hash = None;
        // 新一次下载重置上次的取消标记；关窗回调持有的是同一个 Arc。
        self.updater.download_cancel.store(false, Ordering::Release);
        let cancel = self.updater.download_cancel.clone();
        cx.notify();

        enum Msg {
            Progress(crate::update::DownloadProgress),
            Done(std::result::Result<(PathBuf, [u8; 32]), String>),
        }
        let (tx, rx) = mpsc::channel::<Msg>();
        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let worker_cancel = cancel.clone();
        std::thread::spawn(move || {
            if worker_cancel.load(Ordering::Acquire) {
                flag.store(true, Ordering::Release);
                return;
            }
            let outcome =
                crate::update::download_release_asset_with_hash(&version, Some(&tag), |progress| {
                    // 关窗后不再有接收方：跳过进度上报，别再堆积消息。
                    // net 层的回调是 FnMut(DownloadProgress) 且无返回值，
                    // 无法从这里直接中断 WinHTTP 读取，只能等它自己收尾。
                    if worker_cancel.load(Ordering::Acquire) {
                        return;
                    }
                    let _ = tx.send(Msg::Progress(progress));
                });
            if worker_cancel.load(Ordering::Acquire) {
                // 关窗已置位取消标记：轮询任务会立刻退出并 drop rx，Done 发到
                // 断开的通道也没人处理。worker 自己删掉已落盘的安装包，
                // 避免留下无人认领、要等下次启动才被清理的孤儿文件。
                if let Ok((path, _)) = &outcome {
                    let _ = std::fs::remove_file(path);
                }
                flag.store(true, Ordering::Release);
                return;
            }
            // 取消标记可能在上面检查之后、send 之前/之后才置位：轮询任务
            // 此时可能已经丢弃 rx。send 完再确认一次，确保已落盘的安装包
            // 不会变成无人认领的孤儿文件。
            let downloaded = outcome.as_ref().ok().map(|(path, _)| path.clone());
            let _ = tx.send(Msg::Done(outcome.map_err(|e| e.to_string())));
            if worker_cancel.load(Ordering::Acquire) {
                if let Some(path) = downloaded {
                    let _ = std::fs::remove_file(path);
                }
            }
            flag.store(true, Ordering::Release);
        });

        cx.spawn(async move |this, cx: &mut AsyncApp| {
            while !finished.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                while let Ok(msg) = rx.try_recv() {
                    if this
                        .update(cx, |this, cx| {
                            match msg {
                                Msg::Progress(p) => this.updater.progress = Some(p),
                                Msg::Done(Ok((path, hash))) => {
                                    this.updater.downloading = false;
                                    this.updater.progress = None;
                                    this.updater.installer = Some(path);
                                    this.updater.installer_hash = Some(hash);
                                    this.ok("安装包已下载");
                                }
                                Msg::Done(Err(e)) => {
                                    this.updater.downloading = false;
                                    this.updater.progress = None;
                                    this.fail(format!("下载失败：{e}"));
                                }
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        // 窗口已销毁：轮询任务立刻退出，不再每 150ms 空转。
                        return;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            if cancel.load(Ordering::Acquire) {
                // 关窗竞态：Done 可能刚进通道，轮询就看到 cancel。能取到就删，
                // 取不到则由 worker 在 send 后复查取消标记负责删除。
                while let Ok(msg) = rx.try_recv() {
                    if let Msg::Done(Ok((path, _))) = msg {
                        let _ = std::fs::remove_file(path);
                    }
                }
                return;
            }
            // Drain the final Done message after the worker set its flag.
            while let Ok(msg) = rx.try_recv() {
                if this
                    .update(cx, |this, cx| {
                        if let Msg::Done(Ok((path, hash))) = msg {
                            this.updater.downloading = false;
                            this.updater.progress = None;
                            this.updater.installer = Some(path);
                            this.updater.installer_hash = Some(hash);
                            this.ok("安装包已下载");
                        } else if let Msg::Done(Err(e)) = msg {
                            this.updater.downloading = false;
                            this.updater.progress = None;
                            this.fail(format!("下载失败：{e}"));
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    fn open_downloaded_folder(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.updater.installer.clone() else {
            return;
        };
        if let Some(parent) = path.parent() {
            if let Err(e) = crate::settings::system::open_folder(parent) {
                self.fail(format!("打开下载目录失败：{e}"));
                cx.notify();
            }
        }
    }

    /// 按用户选择的范围拉起下载好的安装包。每用户模式不弹 UAC；全机器模式
    /// 由 ShellExecuteW 的 runas 触发 UAC，被拒时 launch_installer 会返回明确
    /// 错误，而不是静默无反应。启动成功后必须退出应用，否则安装器可能无法
    /// 替换正在运行的 exe。
    fn install_downloaded(&mut self, scope: crate::update::InstallScope, cx: &mut Context<Self>) {
        let Some(path) = self.updater.installer.clone() else {
            return;
        };
        // 下载时验过一次，这里在启动前对磁盘文件再验一次：两次点击之间
        // 文件可能被替换。整文件哈希放到后台线程，避免 UI 卡住。
        let verify_path = path.clone();
        let verify_hash = self.updater.installer_hash;
        let task = cx.background_spawn(async move {
            match verify_hash {
                Some(hash) => crate::update::verify_installer_hash(&verify_path, &hash),
                None => Ok(()),
            }
        });
        cx.spawn(async move |this, cx| {
            let verified = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = verified {
                    this.fail(format!("安装前校验失败：{e}"));
                    cx.notify();
                    return;
                }
                match crate::update::launch_installer(&path, scope) {
                    Ok(()) => {
                        this.ok(match scope {
                            crate::update::InstallScope::CurrentUser => {
                                "安装程序已启动，应用将退出"
                            }
                            crate::update::InstallScope::AllUsers => {
                                "安装程序已启动，应用将退出；请在 UAC 提示中确认"
                            }
                        });
                        cx.notify();
                        cx.quit();
                    }
                    Err(e) => {
                        this.fail(e.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn page_about(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // One button, two jobs: check first, then become the download link
        // once a newer release is known.
        let update_button = if let Some((version, _, _)) = &self.updater.available {
            widgets::button("update-open", format!("前往下载 v{version}")).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.open_update_page(cx)),
            )
        } else {
            widgets::button(
                "update-check",
                if self.updater.checking {
                    "检查中…"
                } else {
                    "检查更新"
                },
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.check_update(cx)),
            )
        };
        let download_label: SharedString = if let Some(path) = &self.updater.installer {
            format!(
                "打开目录（{}）",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
            .into()
        } else if self.updater.downloading {
            match &self.updater.progress {
                Some(p) => format!("下载中… {}%", p.percent().unwrap_or(0)).into(),
                None => "下载中…".into(),
            }
        } else if self.updater.available.is_some() {
            "应用内下载".into()
        } else {
            "检查更新后可用".into()
        };
        let download_button = widgets::button("update-download", download_label).on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                if this.updater.installer.is_some() {
                    this.open_downloaded_folder(cx);
                } else if this.updater.available.is_some() {
                    this.download_update(cx);
                } else {
                    // Never leave a visible button silently dead: explain what
                    // has to happen before it can do anything.
                    this.ok("请先检查更新");
                    cx.notify();
                }
            }),
        );
        let version: SharedString = format!(
            "v{}{}",
            crate::update::current_version(),
            if cfg!(debug_assertions) {
                " · debug"
            } else {
                ""
            }
        )
        .into();
        let mut rows = vec![
            widgets::row(crate::APP_NAME, "轻量截图与文字识别工具。")
                .child(widgets::control(widgets::muted_text(version))),
            widgets::row("检查更新", "从发布页获取最新版本。")
                .child(widgets::control(update_button)),
            widgets::row(
                "应用内下载",
                "下载官方安装包到 %LOCALAPPDATA%\\FastPin\\downloads，不经过浏览器。",
            )
            .child(widgets::control(download_button)),
        ];
        // 安装包落盘后才出现安装入口。范围由用户选：默认每用户安装不弹
        // UAC，需要全机器安装时才提权；两条路径都与安装器的权限声明一致。
        if self.updater.installer.is_some() {
            let install_user = widgets::button("update-install-user", "仅当前用户").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.install_downloaded(crate::update::InstallScope::CurrentUser, cx)
                }),
            );
            let install_all = widgets::button("update-install-all", "所有用户（需管理员）")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.install_downloaded(crate::update::InstallScope::AllUsers, cx)
                    }),
                );
            rows.push(
                widgets::row(
                    "安装更新",
                    "选择安装范围；仅当前用户无需管理员权限，所有用户会弹出 UAC。",
                )
                .child(widgets::control(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(install_user)
                        .child(install_all),
                )),
            );
        }
        widgets::rows(rows)
    }
}
