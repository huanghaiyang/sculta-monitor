//! 在 CPUI 窗口内嵌入 WebView2（wry）显示 Three.js 实时建模控制台。
//! CPUI 的 `Ui` 实现了 `raw_window_handle::HasWindowHandle`，直接把它的原生 HWND 作为
//! 父窗口创建 WebView2 子窗口，按窗口内容区的逻辑坐标定位到右侧区域并随窗口缩放同步。
//! 嵌入失败时降级：右侧改由 CPUI 自己绘制提示与「在浏览器中打开控制台」按钮。

pub struct WebEmbed {
    #[cfg(target_os = "windows")]
    webview: Option<wry::WebView>,
    last_rect: Option<(i32, i32, i32, i32)>,
    /// WebView2 是否创建成功
    pub created: bool,
    /// 是否失败（降级显示提示）
    pub failed: bool,
    pub error: Option<String>,
}

impl WebEmbed {
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            webview: None,
            last_rect: None,
            created: false,
            failed: false,
            error: None,
        }
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }
}

/// 在 CPUI 的 `App::ui` 中调用：首次创建 WebView2 子窗口，之后在区域变化时同步位置尺寸。
/// `parent` 传入 `&*ui`（`Ui` 实现了 `HasWindowHandle`）；矩形为相对窗口内容区左上角的逻辑像素。
#[cfg(target_os = "windows")]
pub fn sync(
    embed: &mut WebEmbed,
    parent: &impl cpui::raw_window_handle::HasWindowHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    url: &str,
    debug: bool,
) {
    if embed.failed {
        return;
    }
    let rect = (x, y, w.max(1), h.max(1));
    use wry::dpi::{LogicalPosition, LogicalSize};
    let wr = || wry::Rect {
        position: LogicalPosition::new(rect.0 as f64, rect.1 as f64).into(),
        size: LogicalSize::new(rect.2 as f64, rect.3 as f64).into(),
    };

    if embed.webview.is_none() {
        let builder = wry::WebViewBuilder::new()
            .with_url(url)
            .with_devtools(debug)
            .with_bounds(wr());
        match builder.build_as_child(&parent) {
            Ok(wv) => {
                embed.webview = Some(wv);
                embed.created = true;
                embed.last_rect = Some(rect);
            }
            Err(err) => {
                embed.failed = true;
                embed.error = Some(format!("WebView2 创建失败: {err}"));
                return;
            }
        }
    }
    if embed.last_rect != Some(rect) {
        embed.last_rect = Some(rect);
        if let Some(wv) = &embed.webview {
            if let Err(err) = wv.set_bounds(wr()) {
                embed.error = Some(format!("set_bounds: {err}"));
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn sync(
    embed: &mut WebEmbed,
    _parent: &impl cpui::raw_window_handle::HasWindowHandle,
    _x: i32,
    _y: i32,
    _w: i32,
    _h: i32,
    _url: &str,
    _debug: bool,
) {
    if !embed.failed {
        embed.failed = true;
        embed.error = Some("当前平台暂不支持内嵌 WebView2，请用浏览器打开控制台".into());
    }
}