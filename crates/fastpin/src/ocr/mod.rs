//! Local PP-OCRv6 recognition. Screenshots never leave the machine.

pub mod reading_order;

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use image::RgbImage;
use oar_ocr::domain::tasks::TextDetectionConfig;
use oar_ocr::oarocr::{OAROCR, OAROCRBuilder};

use crate::error::{Error, Result};
use reading_order::Block;

const DET_MODEL: &str = "PP-OCRv6_det_small.onnx";
const REC_MODEL: &str = "PP-OCRv6_rec_small.onnx";
const DICT: &str = "ppocrv6_dict.txt";

// Loading the models costs ~160 ms, so the session is worth keeping between
// clicks — but a tray-resident app must not sit on an ORT arena forever. How
// long it stays is the user's 设置 → 文本识别 →「本地模型空闲卸载」
// (`config::local_model_idle`, default 60 s, 0 = release right after use).

struct Engine {
    /// Behind an `Arc` so inference can run after the engine mutex is
    /// released — `OAROCR::predict` only needs `&self`.
    ocr: Arc<OAROCR>,
    last_used: Instant,
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
/// Paired with `ENGINE`: the single idle thread waits here and is woken by
/// every request, so new work restarts the idle timer instead of spawning a
/// fresh sleeper thread per recognition.
static IDLE: Condvar = Condvar::new();
static IDLE_THREAD: Once = Once::new();

/// Blocking: ~130 ms warm, ~290 ms cold for local OCR; a network round trip
/// when the user picked cloud OCR in 设置 → 云服务. Call it off the UI thread.
pub fn recognize(bgra: &[u8], w: u32, h: u32, stride: u32) -> Result<String> {
    if crate::config::get().ocr.provider == crate::config::RecognitionProvider::Cloud {
        return recognize_cloud(bgra, w, h, stride);
    }
    recognize_local(bgra, w, h, stride)
}

/// Cloud OCR: the selected cloud API transcribes the image into plain text.
/// Always cloud-backed; selecting a cloud provider without saving any API is
/// reported as a config error rather than silently falling back to local.
fn recognize_cloud(bgra: &[u8], w: u32, h: u32, stride: u32) -> Result<String> {
    let cfg = crate::translate::resolve_cloud_api(&crate::config::get().ocr.api_id)?;
    let image = crate::vision::image_data_url(bgra, w, h, stride)?;
    let body = serde_json::json!({
        "model": cfg.model,
        "messages": [
            { "role": "system", "content": "Transcribe all readable text in this image as plain text. Output only the text, preserving line breaks; no explanation, no Markdown." },
            { "role": "user", "content": [
                { "type": "text", "text": "Transcribe this image faithfully." },
                { "type": "image_url", "image_url": { "url": image } }
            ]}
        ],
        "temperature": 0,
    })
    .to_string();
    let reply = crate::translate::post_json_vision(
        &crate::translate::endpoint(&cfg.base_url),
        &cfg.key,
        &body,
        cfg.timeout_seconds,
    )?;
    crate::translate::message_content(&reply)
        .ok_or_else(|| Error::new("云端识别服务没有返回文字内容"))
}

fn recognize_local(bgra: &[u8], w: u32, h: u32, stride: u32) -> Result<String> {
    let image = to_rgb(bgra, w, h, stride)?;

    ensure_idle_thread();

    let ocr = {
        let mut guard = lock();
        if guard.is_none() {
            *guard = Some(Engine {
                ocr: Arc::new(build()?),
                last_used: Instant::now(),
            });
        }
        let engine = guard.as_mut().expect("just populated");
        engine.last_used = Instant::now();
        // Restart the idle timer under the same lock the waiter uses, so a
        // wakeup can never be lost between the update and the notify.
        IDLE.notify_all();
        Arc::clone(&engine.ocr)
    }; // the mutex is released before the (slow) inference starts

    let result = ocr.predict(vec![image]);

    let pages = result.map_err(|e| Error::new(format!("文字识别失败：{e}")))?;
    let blocks: Vec<Block> = pages
        .into_iter()
        .flat_map(|page| page.text_regions)
        .filter_map(|region| {
            Some(Block {
                text: region.text?.to_string(),
                poly: region
                    .bounding_box
                    .points
                    .iter()
                    .map(|p| (p.x as f64, p.y as f64))
                    .collect(),
            })
        })
        .collect();
    Ok(reading_order::to_plain_text(&blocks))
}

/// Minimal integrity sniff for a model file. "Non-empty" is not enough: an
/// interrupted transfer leaves a non-zero but truncated ONNX, which ORT only
/// rejects later in `build()` — after the resources page has already painted a
/// green dot. Read only the first 16 bytes (never the whole file) and require a
/// conservative size floor; real ONNX models and the dictionary are tens of KB
/// at least. ONNX is protobuf (usually starting with `0x08`), but encoders and
/// versions differ, so only require a non-zero head rather than a strict magic
/// match — enough to reject the common zero-filled / stub-file cases without
/// false-negatives on valid models.
fn looks_like_onnx(path: &std::path::Path) -> bool {
    const MIN_BYTES: u64 = 4096;
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() < MIN_BYTES {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 16];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    read > 0 && head[..read].iter().any(|&byte| byte != 0)
}

/// 字典是文本文件，不是 ONNX：只要求非空且首块内容可读、含换行，不能套用
/// 模型的 4 KiB 门槛，否则有效的小字典会被误判成模型缺失。
fn looks_like_dictionary(path: &std::path::Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4096];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    read > 0
        && head[..read].iter().any(|&byte| byte != 0)
        && (head[..read].contains(&b'\n') || meta.len() <= 4096)
}

/// True when `dir` holds all three model files that pass the integrity sniff.
/// A zero-byte or truncated file is what an interrupted copy/download leaves
/// behind, and ORT refuses it later, so it counts as missing. Unreadable
/// entries count as missing too. `engine_status` and `models_available` call
/// this directly, and `build` applies the same per-file sniff, so the green dot
/// cannot disagree with what OCR actually accepts.
pub fn models_present_in(dir: &std::path::Path) -> bool {
    [DET_MODEL, REC_MODEL]
        .iter()
        .all(|file| looks_like_onnx(&dir.join(file)))
        && looks_like_dictionary(&dir.join(DICT))
}

/// Whether the resolved model directory can drive OCR. There is no fallback
/// recognizer in this build, so a missing model means OCR is simply off.
pub fn models_available() -> bool {
    models_dir()
        .map(|dir| models_present_in(&dir))
        .unwrap_or(false)
}

/// Where [`engine_status`] found the models. The distinction exists so the
/// settings page never paints a green "installed" dot for a `cargo run` build
/// that is merely leaning on the source tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelOrigin {
    /// A user-chosen directory, `FASTPIN_MODELS`, or `models\ocr` next to the
    /// executable — a real installation.
    Installed,
    /// Only `<CARGO_MANIFEST_DIR>/../../models/ocr` exists (unusual target
    /// layouts). The common source-tree run is caught earlier by the exe path
    /// and reported as installed, because those models are fully usable.
    #[allow(dead_code)]
    DevFallback,
}

/// Everything the resources page renders about the engine. Recomputed on every
/// render, so deleting or replacing model files outside the app updates the
/// dot and the label together.
#[derive(Clone, Debug)]
pub struct EngineStatus {
    /// Green dot only when an installed directory is complete.
    pub available: bool,
    /// The directory OCR actually reads, shown so the page cannot imply the
    /// program directory when the resolved path is elsewhere.
    pub dir: Option<PathBuf>,
    pub label: &'static str,
}

/// Pure decision behind [`engine_status`], split out so the non-green branches
/// are testable without the real machine's model folder.
fn classify(present: bool, origin: ModelOrigin, configured: bool) -> (bool, &'static str) {
    match (origin, present) {
        (ModelOrigin::Installed, true) => (true, "PP-OCRv6 Small"),
        (ModelOrigin::Installed, false) if configured => (false, "该目录缺少模型文件"),
        (ModelOrigin::Installed, false) => (false, "模型缺失，识别不可用"),
        // `cargo run` builds can OCR from the repo, but nothing is installed.
        (ModelOrigin::DevFallback, true) => (false, "源码目录模型，未安装"),
        (ModelOrigin::DevFallback, false) => (false, "模型缺失，识别不可用"),
    }
}

pub fn engine_status() -> EngineStatus {
    let configured = crate::config::get().ocr.models_dir.is_some();
    let Ok((dir, origin)) = resolve_models_dir() else {
        return EngineStatus {
            available: false,
            dir: None,
            label: "模型缺失，识别不可用",
        };
    };
    let (available, label) = classify(models_present_in(&dir), origin, configured);
    EngineStatus {
        available,
        dir: Some(dir),
        label,
    }
}

/// A panic while holding the lock must not disable OCR for the rest of the
/// session — the session behind it is still usable.
fn lock() -> std::sync::MutexGuard<'static, Option<Engine>> {
    ENGINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 丢弃已缓存的引擎并唤醒空闲线程，使下一次 `recognize` 按当前的模型目录重建。
/// 模型目录被修改 / 清空、或设置被重置后必须调用：否则已加载的 `ENGINE` 最长
/// 一个空闲卸载周期内仍会用旧模型识别，用户换了目录却看不到变化。
pub fn invalidate_engine() {
    *lock() = None;
    // 让正在 wait_timeout 的空闲线程立刻醒来（它看到 None 会重新等待），
    // 避免旧的等待状态与新引擎相互干扰。
    IDLE.notify_all();
}

fn build() -> Result<OAROCR> {
    let dir = models_dir()?;
    // 与 engine_status / models_present_in 使用同一套完整性判定：截断或
    // 全零的模型不能在这里才被发现。
    for file in [DET_MODEL, REC_MODEL] {
        let path = dir.join(file);
        if !looks_like_onnx(&path) {
            return Err(Error::new(format!(
                "识别模型缺失或不完整：{}",
                path.display()
            )));
        }
    }
    let dict = dir.join(DICT);
    if !looks_like_dictionary(&dict) {
        return Err(Error::new(format!(
            "识别字典缺失或不完整：{}",
            dict.display()
        )));
    }
    OAROCRBuilder::new(
        dir.join(DET_MODEL).to_string_lossy().into_owned(),
        dir.join(REC_MODEL).to_string_lossy().into_owned(),
        dir.join(DICT).to_string_lossy().into_owned(),
    )
    // PaddleOCR's own PP-OCRv6 defaults; they hold up on screen text.
    .text_detection_config(TextDetectionConfig {
        score_threshold: 0.2,
        box_threshold: 0.45,
        unclip_ratio: 1.4,
        max_candidates: 3000,
        ..Default::default()
    })
    .build()
    .map_err(|e| Error::new(format!("识别引擎初始化失败：{e}")))
}

/// 默认模型目录永远是程序安装位置旁的 `models\ocr`，与设置页展示的默认值
/// 一致；只有调试构建才额外允许仓库内的开发副本。
pub fn default_models_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let base = exe
        .parent()
        .ok_or_else(|| Error::new("executable has no parent directory"))?;
    Ok(base.join("models").join("ocr"))
}

/// `settings.json` wins, then `FASTPIN_MODELS`, then the install layout the C#
/// build already uses. A source-tree fallback keeps `cargo run` and locally
/// built release binaries usable; an installed layout never matches it.
fn resolve_models_dir() -> Result<(PathBuf, ModelOrigin)> {
    if let Some(dir) = crate::config::get().ocr.models_dir {
        return Ok((dir, ModelOrigin::Installed));
    }
    if let Some(dir) = std::env::var_os("FASTPIN_MODELS") {
        return Ok((PathBuf::from(dir), ModelOrigin::Installed));
    }
    let shipped = default_models_dir()?;
    if models_present_in(&shipped) {
        return Ok((shipped, ModelOrigin::Installed));
    }
    // 旧布局：0.8.0 把 OCR 文件直接放在 `models\`，更早版本放在 `models\v6`。
    // 升级后 `models\` 可能因为翻译模型而存在，但里面还没有这三个文件，所以
    // 按文件齐全与否回退，避免把能用的模型误判成缺失。
    let Some(install_models) = shipped.parent() else {
        return Ok((shipped, ModelOrigin::Installed));
    };
    if models_present_in(install_models) {
        return Ok((install_models.to_path_buf(), ModelOrigin::Installed));
    }
    let legacy = install_models.join("v6");
    if models_present_in(&legacy) {
        return Ok((legacy, ModelOrigin::Installed));
    }
    if shipped.is_dir() {
        return Ok((shipped, ModelOrigin::Installed));
    }
    // 直接从源码树运行 `target\<profile>\FastPin.exe`：仓库根的 models\ocr 就是
    // 现成的模型副本（发布包会把同一份复制到 exe 旁）。只有仓库根同时存在
    // Cargo.toml 才采用，已安装版本不会把上级目录误当成仓库。
    if let Some(repo) = repo_models_dir() {
        return Ok((repo, ModelOrigin::Installed));
    }
    #[cfg(debug_assertions)]
    {
        let repo = PathBuf::from(REPO_MODELS);
        if models_present_in(&repo) {
            return Ok((repo, ModelOrigin::DevFallback));
        }
        if let Some(root) = repo.parent() {
            if models_present_in(root) {
                return Ok((root.to_path_buf(), ModelOrigin::DevFallback));
            }
            let legacy = root.join("v6");
            if models_present_in(&legacy) {
                return Ok((legacy, ModelOrigin::DevFallback));
            }
        }
    }
    Ok((shipped, ModelOrigin::Installed))
}

/// 源码树里的模型目录 `<repo>\models\ocr`：由 `target\<profile>\FastPin.exe`
/// 上溯三级得到，并要求仓库根存在 `Cargo.toml`。
fn repo_models_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    repo_models_from(&exe)
}

/// [`repo_models_dir`] 的纯路径部分，便于用固定 exe 路径单测。优先新布局
/// `models\ocr`，再按 0.8.0 的 `models\`、更早的 `models\v6` 回退。
fn repo_models_from(exe: &std::path::Path) -> Option<PathBuf> {
    let root = exe.parent()?.parent()?.parent()?;
    if !root.join("Cargo.toml").is_file() {
        return None;
    }
    let models = root.join("models");
    let candidates = [models.join("ocr"), models.clone(), models.join("v6")];
    candidates
        .iter()
        .find(|dir| models_present_in(dir))
        .cloned()
        .or_else(|| candidates.into_iter().find(|dir| dir.is_dir()))
}

fn models_dir() -> Result<PathBuf> {
    resolve_models_dir().map(|(dir, _)| dir)
}

/// 仅调试构建使用的仓库内副本；发布版不引用源码路径。
#[cfg(debug_assertions)]
const REPO_MODELS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../models/ocr");

/// Pure form of the idle policy, split out so the timeout rule is testable
/// without sleeping or loading a model. `limit == 0` means 用完立即卸载.
fn should_drop(last_used: Instant, now: Instant, limit: Duration) -> bool {
    now.saturating_duration_since(last_used) >= limit
}

/// How long the idle thread should sleep before checking again. `None`
/// (nothing loaded) parks it until the next request or setting change wakes it.
fn idle_wait(last_used: Option<Instant>, now: Instant, limit: Duration) -> Duration {
    match last_used {
        None => Duration::from_secs(3600),
        Some(t) => {
            limit.saturating_sub(now.saturating_duration_since(t)) + Duration::from_millis(200)
        }
    }
}

/// 设置页改了「本地模型空闲卸载」后调用：唤醒空闲线程按新时长重新计时，
/// 改短时已加载的模型立刻按新规则释放，不必等旧的超时走完。在锁内通知才
/// 不会丢唤醒；冷启动建引擎时会持锁一小段，所以放到短命线程里，不阻塞 UI。
pub fn wake_idle() {
    let _ = std::thread::Builder::new()
        .name("fastpin-ocr-idle-wake".into())
        .spawn(|| {
            let _guard = lock();
            IDLE.notify_all();
        });
}

/// One detached thread for the whole process. Every request (and every change
/// of the idle setting) wakes it via `IDLE.notify_all`; it re-reads the
/// configured timeout and releases the engine only once a full idle period
/// really elapsed, so the ORT arena is freed without a new sleeper thread per
/// recognition. With 用完立即卸载 the engine is dropped as soon as the request
/// has woken this thread; the in-flight `predict` keeps its own `Arc`, so the
/// session is actually freed the moment that recognition returns. Each
/// recognition is a separate operation, so with 0 every one cold-loads
/// (~160 ms) — that is the trade-off the user chose.
fn idle_loop() {
    let mut guard = lock();
    loop {
        let limit = crate::config::local_model_idle();
        let now = Instant::now();
        if guard
            .as_ref()
            .is_some_and(|e| should_drop(e.last_used, now, limit))
        {
            *guard = None;
            crate::perf::log_app("ocr: engine idle, released");
        }
        let wait = idle_wait(guard.as_ref().map(|e| e.last_used), now, limit);
        let (g, _) = IDLE
            .wait_timeout(guard, wait)
            .unwrap_or_else(|e| e.into_inner());
        guard = g;
    }
}

fn ensure_idle_thread() {
    IDLE_THREAD.call_once(|| {
        // Best effort: if the thread cannot spawn, OCR still works, it just
        // keeps the engine loaded until the process exits.
        let _ = std::thread::Builder::new()
            .name("fastpin-ocr-idle".into())
            .spawn(idle_loop);
    });
}

fn to_rgb(bgra: &[u8], w: u32, h: u32, stride: u32) -> Result<RgbImage> {
    if w == 0 || h == 0 {
        return Err(Error::new("待识别图像无效"));
    }
    let need = (h - 1) as usize * stride as usize + w as usize * 4;
    if bgra.len() < need {
        return Err(Error::new("待识别图像无效"));
    }
    // 3 B/px RGB buffer: validate against the shared budget and allocate
    // fallibly instead of the old unbounded `Vec::with_capacity(w*h*3)`.
    let budget = crate::image_budget::BUDGET;
    let len = budget
        .checked_bytes(w as u64, h as u64, 3)
        .map_err(|e| Error::new(format!("待识别图像无效：{e}")))?;
    let mut buf = budget
        .alloc_zeroed(len)
        .map_err(|e| Error::new(format!("待识别图像无效：{e}")))?;
    for y in 0..h as usize {
        let row = &bgra[y * stride as usize..];
        for x in 0..w as usize {
            let p = &row[x * 4..];
            let i = (y * w as usize + x) * 3;
            buf[i] = p[2];
            buf[i + 1] = p[1];
            buf[i + 2] = p[0];
        }
    }
    RgbImage::from_raw(w, h, buf).ok_or_else(|| Error::new("待识别图像无效"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Unique scratch directory; the real model folders are never touched.
    /// Lives under target/ because %TEMP% is blocked by the harness sandbox.
    fn scratch(name: &str) -> PathBuf {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("ocr-tests")
            .join(format!("fastpin-ocr-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_models(dir: &std::path::Path, bytes: usize) {
        for file in [DET_MODEL, REC_MODEL] {
            fs::write(dir.join(file), vec![7u8; bytes]).unwrap();
        }
        let mut dict = vec![b'a'; bytes];
        if bytes > 0 {
            dict[0] = b'\n';
        }
        fs::write(dir.join(DICT), dict).unwrap();
    }

    #[test]
    fn models_need_three_non_empty_files() {
        let dir = scratch("present");
        assert!(!models_present_in(&dir), "empty directory");

        write_models(&dir, 0);
        assert!(!models_present_in(&dir), "zero-byte files");

        fs::remove_file(dir.join(REC_MODEL)).unwrap();
        assert!(!models_present_in(&dir), "one file missing");

        write_models(&dir, 4_096);
        assert!(models_present_in(&dir), "all three pass the sniff");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_models_dir_is_next_to_the_executable() {
        let dir = default_models_dir().expect("current exe has a parent");
        assert_eq!(
            dir.file_name().and_then(|n| n.to_str()),
            Some("ocr"),
            "{}",
            dir.display()
        );
        assert_eq!(
            dir.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("models"),
            "{}",
            dir.display()
        );
    }

    #[test]
    fn a_short_dictionary_is_not_treated_as_a_missing_model() {
        let dir = scratch("short-dict");
        write_models(&dir, 4_096);
        fs::write(dir.join(DICT), b"a\nb\n").unwrap();
        assert!(models_present_in(&dir), "dictionary is a small text file");
        fs::write(dir.join(DICT), b"").unwrap();
        assert!(
            !models_present_in(&dir),
            "empty dictionary is still missing"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn integrity_sniff_rejects_short_and_all_zero_files() {
        let dir = scratch("sniff");
        let file = dir.join("candidate.onnx");

        fs::write(&file, vec![8u8; 15]).unwrap();
        assert!(!looks_like_onnx(&file), "below the 4 KiB floor");

        fs::write(&file, vec![0u8; 8_192]).unwrap();
        assert!(!looks_like_onnx(&file), "zero-filled stub is not a model");

        let mut good = vec![0u8; 8_192];
        good[0] = 0x08; // protobuf field 1: ONNX ir_version
        fs::write(&file, &good).unwrap();
        assert!(looks_like_onnx(&file), "non-zero head with enough bytes");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_truncated_model_is_enough_to_report_missing() {
        let dir = scratch("integrity");
        write_models(&dir, 8_192);
        assert!(models_present_in(&dir), "all three intact");

        fs::write(dir.join(REC_MODEL), vec![0u8; 8_192]).unwrap();
        assert!(!models_present_in(&dir), "zeroed rec model");

        fs::write(dir.join(REC_MODEL), vec![7u8; 8_192]).unwrap();
        fs::write(dir.join(DET_MODEL), vec![8u8; 16]).unwrap();
        assert!(!models_present_in(&dir), "truncated det model");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn models_in_a_missing_directory_are_unavailable() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("ocr-tests")
            .join("does-not-exist");
        assert!(!models_present_in(&dir));
    }

    #[test]
    fn classify_never_greens_a_missing_or_uninstalled_engine() {
        let (available, label) = classify(true, ModelOrigin::Installed, false);
        assert!(available);
        assert_eq!(label, "PP-OCRv6 Small");

        assert!(!classify(false, ModelOrigin::Installed, false).0);
        assert!(!classify(false, ModelOrigin::Installed, true).0);
        // A complete repo fallback still means "nothing installed".
        let (available, label) = classify(true, ModelOrigin::DevFallback, false);
        assert!(!available);
        assert!(label.contains("未安装"));
        assert!(!classify(false, ModelOrigin::DevFallback, false).0);
    }

    #[test]
    fn repo_models_from_requires_a_cargo_workspace_root() {
        // 用仓库自己的 target 临时目录而不是 %TEMP%：沙箱/共享 TEMP 下
        // create_dir_all 会遇到权限或残留目录冲突。
        let root = scratch("repo-models");
        let models = root.join("models").join("ocr");
        fs::create_dir_all(&models).unwrap();
        let exe = root.join("target").join("release").join("FastPin.exe");

        // 只有 models 没有 Cargo.toml：不是源码树，不能采用。
        assert_eq!(repo_models_from(&exe), None);
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        assert_eq!(repo_models_from(&exe), Some(models));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn repo_models_from_prefers_ocr_then_older_layouts() {
        let root = scratch("repo-models-layouts");
        let models = root.join("models");
        let ocr = models.join("ocr");
        let legacy = models.join("v6");
        fs::create_dir_all(&legacy).unwrap();
        write_models(&legacy, 8_192);
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        let exe = root.join("target").join("release").join("FastPin.exe");

        assert_eq!(repo_models_from(&exe), Some(legacy.clone()));

        // 0.8.0 的平铺布局优先于更早的 v6。
        write_models(&models, 8_192);
        assert_eq!(repo_models_from(&exe), Some(models.clone()));

        // 新布局 models\ocr 最优先。
        fs::create_dir_all(&ocr).unwrap();
        write_models(&ocr, 8_192);
        assert_eq!(repo_models_from(&exe), Some(ocr));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn to_rgb_drops_alpha_and_honours_stride() {
        // 2x2 BGRA with 4 bytes of row padding.
        let stride = 2 * 4 + 4;
        let mut bgra = vec![0u8; stride * 2];
        for (i, px) in [[10, 20, 30], [40, 50, 60], [70, 80, 90], [100, 110, 120]]
            .iter()
            .enumerate()
        {
            let at = (i / 2) * stride + (i % 2) * 4;
            bgra[at..at + 4].copy_from_slice(&[px[0], px[1], px[2], 255]);
        }
        let img = to_rgb(&bgra, 2, 2, stride as u32).expect("valid bitmap");
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10]);
        assert_eq!(img.get_pixel(1, 0).0, [60, 50, 40]);
        assert_eq!(img.get_pixel(0, 1).0, [90, 80, 70]);
        assert_eq!(img.get_pixel(1, 1).0, [120, 110, 100]);
    }

    #[test]
    fn to_rgb_rejects_short_buffers() {
        assert!(to_rgb(&[0; 4], 2, 2, 8).is_err());
        assert!(to_rgb(&[], 0, 0, 0).is_err());
    }

    #[test]
    fn to_rgb_refuses_dimensions_outside_the_budget() {
        // A full, in-range input buffer: only the budget can refuse this.
        let stride = 16_385 * 4;
        let bgra = vec![0u8; 16_385 * 4];
        assert!(to_rgb(&bgra, 16_385, 1, stride).is_err());
        assert!(to_rgb(&[], 0, 10, 40).is_err());
    }

    #[test]
    fn idle_policy_drops_only_after_a_full_timeout() {
        // Use a future base so subtracting can never underflow the clock.
        let base = Instant::now() + Duration::from_secs(1000);
        let minute = Duration::from_secs(60);
        assert!(!should_drop(base, base, minute));
        assert!(!should_drop(base - Duration::from_secs(59), base, minute));
        assert!(should_drop(base - minute, base, minute));
        assert!(should_drop(
            base - minute - Duration::from_secs(1),
            base,
            minute
        ));
        // 0 = 用完立即卸载：刚用过也释放。
        assert!(should_drop(base, base, Duration::ZERO));
        // 15 分钟档。
        let quarter = Duration::from_secs(900);
        assert!(!should_drop(base - Duration::from_secs(899), base, quarter));
        assert!(should_drop(base - quarter, base, quarter));
        // last_used 在 now 之后（时钟比较竞态）不会 panic，也不释放。
        assert!(!should_drop(base + Duration::from_secs(1), base, minute));
    }

    #[test]
    fn idle_wait_tracks_remaining_time() {
        let base = Instant::now() + Duration::from_secs(1000);
        let minute = Duration::from_secs(60);
        let slack = Duration::from_millis(200);
        assert_eq!(idle_wait(None, base, minute), Duration::from_secs(3600));
        assert_eq!(idle_wait(Some(base), base, minute), minute + slack);
        assert_eq!(
            idle_wait(Some(base - Duration::from_secs(45)), base, minute),
            Duration::from_secs(15) + slack
        );
        // 已过期 / 立即档：只留一点余量，下一轮就会释放。
        assert_eq!(idle_wait(Some(base - minute * 2), base, minute), slack);
        assert_eq!(idle_wait(Some(base), base, Duration::ZERO), slack);
    }
}
