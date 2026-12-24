//! 在 GPUI 窗口内嵌入 WebView2（wry）显示 Three.js 实时建模控制台。
//! 通过 GPUI `canvas` 元素的 prepaint 回调用拿到右侧区域的矩形，把 WebView2 的子 HWND
//! 放到对应位置并随窗口缩放同步。嵌入失败时降级为提示（可用浏览器打开同一 URL）。

use gpui::{Bounds, Pixels, Window};
use std::cell::RefCell;
use std::rc::Rc;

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

/// 在 GPUI 的 prepaint 阶段调用：首次创建 WebView2，之后在布局变化时同步位置尺寸。
pub fn sync(embed: &Rc<RefCell<WebEmbed>>, bounds: Bounds<Pixels>, window: &mut Window, url: &str, debug: bool) {
    let mut e = embed.borrow_mut();
    if e.failed {
        return;
    }
    let x = bounds.origin.x.as_f32().round() as i32;
    let y = bounds.origin.y.as_f32().round() as i32;
    let w = bounds.size.width.as_f32().round().max(1.0) as i32;
    let h = bounds.size.height.as_f32().round().max(1.0) as i32;
    let rect = (x, y, w, h);

    #[cfg(target_os = "windows")]
    {
        use wry::dpi::{LogicalPosition, LogicalSize};
        if e.webview.is_none() {
            let wr = wry::Rect {
                position: LogicalPosition::new(x as f64, y as f64).into(),
                size: LogicalSize::new(w as f64, h as f64).into(),
            };
            let builder = wry::WebViewBuilder::new()
                .with_url(url)
                .with_devtools(debug)
                .with_bounds(wr);
            match builder.build_as_child(&*window) {
                Ok(wv) => {
                    e.webview = Some(wv);
                    e.created = true;
                    e.last_rect = Some(rect);
                }
                Err(err) => {
                    e.failed = true;
                    e.error = Some(format!("WebView2 创建失败: {err}"));
                    return;
                }
            }
        }
        if e.last_rect != Some(rect) {
            e.last_rect = Some(rect);
            if let Some(wv) = &e.webview {
                let wr = wry::Rect {
                    position: LogicalPosition::new(x as f64, y as f64).into(),
                    size: LogicalSize::new(w as f64, h as f64).into(),
                };
                if let Err(err) = wv.set_bounds(wr) {
                    e.error = Some(format!("set_bounds: {err}"));
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, url, debug);
        e.failed = true;
        e.error = Some("当前平台暂不支持内嵌 WebView2，请用浏览器打开控制台".into());
    }
}