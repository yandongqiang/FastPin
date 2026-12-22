//! 窗口外框与通用行控件：品牌 logo、标题栏、导航栏、搜索框、页头、搜索结果、页面分发，以及下拉/数字行等共用行构造。从 settings/mod.rs 原样搬出（S10）。

use super::*;

/// Closed dropdown width. Wide enough for the longest model label
/// (`轻量・仅中英（Haidass 143M，188 MB）`) without clipping; the row stacks the
/// control below its label when the window cannot spare this width.
pub(super) const INLINE_FIELD_W: f32 = 320.;

/// Offset from a field's top edge to its open option list: the 32px field plus
/// a 4px gap. Measured from the field itself rather than the row, so a row that
/// wrapped its control onto a second line still opens the list right below it.
pub(super) const DROPDOWN_TOP: f32 = 36.;
/// 标题栏搜索框的高度；标题栏本身 34px。
pub(super) const SEARCH_H: f32 = 26.;

/// The FastPin mark, decoded once per process.
///
/// `include_bytes!` keeps the logo independent of the working directory, and
/// the 1254² source is downscaled to 64² before it reaches the GPU: a 28 px
/// brand mark has no use for six megabytes of texture. The transparent variant
/// is used rather than `fastpin.png` because the titlebar sits on the window
/// surface, where the source's white card would still show as a white tile.
fn brand_logo() -> Option<Arc<RenderImage>> {
    static LOGO: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    LOGO.get_or_init(|| {
        let mut decoded = image::load_from_memory(include_bytes!(
            "../../../../assets/logo/fastpin-transparent.png"
        ))
        .ok()?
        .to_rgba8();
        // Both calls are no-ops on the generated asset; they keep a stale or
        // hand-edited PNG from bringing the white card back.
        crate::brand_icon::clear_edge_white(&mut decoded, crate::brand_icon::WHITE_THRESHOLD);
        crate::brand_icon::de_white_transparent(&mut decoded);
        let mut small = crate::brand_icon::resize_icon(&decoded, 64);
        // gpui's polychrome atlas is B8G8R8A8 (the layout the screenshot path
        // already feeds it) and the sprite blend is straight alpha, so the
        // decoded RGBA needs only an R/B swap — without it the blue mark
        // would render orange.
        for pixel in small.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(small)])))
    })
    .clone()
}

/// Brand mark at `size`; falls back to a letter tile if the decode fails so
/// the pane never renders blank.
fn logo_element(size: f32) -> gpui::AnyElement {
    match brand_logo() {
        Some(image) => img(ImageSource::Render(image))
            .w(px(size))
            .h(px(size))
            .into_any_element(),
        None => div()
            .flex_none()
            .w(px(size))
            .h(px(size))
            .rounded(px(7.))
            .bg(widgets::accent())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(size * 0.55))
            .font_weight(FontWeight::BOLD)
            .text_color(theme::on_accent())
            .child("F")
            .into_any_element(),
    }
}

impl SettingsView {
    /// A row whose right side is a dropdown. The open list is positioned
    /// absolutely and painted in the deferred pass, so it overlays the rows
    /// below instead of reflowing the page. Callers build the option rows
    /// themselves: each carries its own click handler.
    pub(super) fn select_row(
        &self,
        cx: &mut Context<Self>,
        which: SelectId,
        header: &'static str,
        desc: &'static str,
        current: SharedString,
        rows: Vec<gpui::Stateful<gpui::Div>>,
    ) -> gpui::Div {
        let open = self.open_select == Some(which);
        let field = widgets::select(
            SharedString::from(format!("select-{}", which as u8)),
            current,
            open,
            Some(INLINE_FIELD_W),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.open_select = if open { None } else { Some(which) };
                cx.notify();
            }),
        );
        // The open list hangs off the control itself: the row wraps the control
        // below the label on narrow windows, so anchoring to the row would
        // overlay the field instead of sitting under it.
        let control = widgets::control(field).relative().when(open, |el| {
            el.child(deferred(
                div()
                    .absolute()
                    .top(px(DROPDOWN_TOP))
                    .right(px(0.))
                    .w(px(INLINE_FIELD_W))
                    .child(
                        widgets::select_list(SharedString::from(format!(
                            "select-list-{}",
                            which as u8
                        )))
                        .children(rows),
                    ),
            ))
        });
        widgets::row(header, desc).child(control)
    }

    /// 从配置枚举的 `ALL`/`id`/`label` 生成一行下拉，截屏页新增的枚举共用它。
    /// `apply` 返回是否真的改了值，未变化时不写文件。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enum_select_row<T, F>(
        &self,
        cx: &mut Context<Self>,
        which: SelectId,
        header: &'static str,
        desc: &'static str,
        current: T,
        all: &[T],
        id_of: fn(T) -> &'static str,
        label_of: fn(T) -> &'static str,
        apply: F,
    ) -> gpui::Div
    where
        T: Copy + PartialEq + 'static,
        F: Fn(&mut Settings, T) -> bool + Clone + 'static,
    {
        let current_label: SharedString = label_of(current).into();
        let rows: Vec<gpui::Stateful<gpui::Div>> = all
            .iter()
            .copied()
            .map(|value| {
                let apply = apply.clone();
                widgets::select_option(
                    SharedString::from(format!("{which:?}-{}", id_of(value))),
                    label_of(value),
                    value == current,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if apply(&mut this.settings, value) {
                            this.persist(cx);
                        } else {
                            cx.notify();
                        }
                    }),
                )
            })
            .collect();
        self.select_row(cx, which, header, desc, current_label, rows)
    }

    // ---- chrome ------------------------------------------------------------

    /// Caption drawn by the gpui-component `TitleBar`: the component owns the
    /// 34px height, the gradient and bottom hairline, the min/max/close
    /// controls, the `WindowControlArea` hit areas and `start_window_move`
    /// dragging. The app content is the brand mark, the window title, and the
    /// search field centred between them and the window buttons.
    ///
    /// This is the only place the product title is drawn; the left rail starts
    /// with its navigation items.
    pub(super) fn titlebar(&self, search_focused: bool) -> impl IntoElement {
        gpui_kit::component::TitleBar::new()
            .pl(px(14.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(9.))
                    .child(
                        div()
                            .flex_none()
                            .w(px(24.))
                            .h(px(24.))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .child(logo_element(24.)),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::primary_fg())
                            .child(format!("{} 设置", crate::APP_NAME)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .items_center()
                    .justify_center()
                    .child(self.search_field(search_focused)),
            )
    }

    pub(super) fn nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let reset_label = if self.confirm_reset_all {
            "再次点击确认重置"
        } else {
            "重置所有设置"
        };
        div()
            .flex_none()
            .w(px(200.))
            .h_full()
            .flex()
            .flex_col()
            .bg(widgets::nav_bg())
            .child(
                div()
                    .id("settings-nav")
                    .flex_1()
                    .overflow_y_scroll()
                    .pt(px(10.))
                    .pb(px(6.))
                    .children(Page::ALL.map(|page| {
                        widgets::nav_item(
                            SharedString::from(format!("nav-{}", page.id())),
                            page.icon(),
                            page.title(),
                            self.page == page,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| this.go_page(page, window, cx)),
                        )
                    })),
            )
            .child(div().p(px(14.)).child(
                widgets::danger_button("reset-all", reset_label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.confirm_reset_all {
                            this.reset_all(cx);
                        } else {
                            this.confirm_reset_all = true;
                            this.ok(
                                "再次点击确认：将清除全部设置、删除已保存的 API Key 并关闭开机启动",
                            );
                            cx.notify();
                        }
                    }),
                ),
            ))
    }

    /// The global search input, drawn inside the title bar. `occlude` matters:
    /// the title bar marks its whole strip as a drag area, and without it the
    /// drag hitbox wins the OS hit test over the field, so clicks would move
    /// the window instead of focusing the input.
    ///
    /// 26px 高的圆角矩形（原来是 32px 高、16px 圆角的胶囊形），在 34px 的
    /// 标题栏里上下各留 4px；圆角取主题的 `radius`（默认 6），与本窗口按钮 /
    /// 下拉一致。聚焦时边框
    /// 换成强调色，与窗口里其它输入框一致。
    fn search_field(&self, focused: bool) -> impl IntoElement {
        div()
            .occlude()
            .w(px(480.))
            .h(px(SEARCH_H))
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .rounded(theme::radius())
            .bg(widgets::input_bg())
            .border_1()
            .border_color(if focused {
                widgets::accent()
            } else {
                theme::border()
            })
            .child(
                gpui::svg()
                    .path("settings/search.svg")
                    .w(px(13.))
                    .h(px(13.))
                    .flex_none()
                    .text_color(theme::secondary_fg()),
            )
            .child(div().flex_1().min_w(px(0.)).child(self.search.clone()))
    }

    pub(super) fn heading(
        &self,
        title: impl Into<SharedString>,
        desc: impl Into<SharedString>,
        allow_reset: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let can_reset = allow_reset && (self.page.has_config() || self.page == Page::General);
        div()
            .w_full()
            .flex()
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(16.))
            .pt(px(20.))
            .pb(px(16.))
            .child(widgets::page_heading(title, desc))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .when(!self.status.is_empty(), |el| {
                        el.child(widgets::status_pill(self.status.clone(), self.status_error))
                    })
                    .when(can_reset, |el| {
                        el.child(
                            widgets::primary_button("reset-page", "重置本页设置").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.reset_page(cx)),
                            ),
                        )
                    }),
            )
    }

    // ---- pages -------------------------------------------------------------

    /// A numeric/colour text field whose observer parses and clamps the typed
    /// value, then persists only when the stored setting actually changed.
    /// `apply` returns whether it changed anything.
    pub(super) fn number_field<F>(
        cx: &mut Context<Self>,
        subscriptions: &mut Vec<Subscription>,
        value: String,
        placeholder: &'static str,
        apply: F,
    ) -> Entity<TextInput>
    where
        F: Fn(&mut Settings, &str) -> bool + 'static,
    {
        let input = cx.new(|cx| TextInput::new(cx, value, placeholder, false));
        subscriptions.push(cx.observe(&input, move |this, input, cx| {
            let raw = input.read(cx).text().to_string();
            if apply(&mut this.settings, &raw) {
                this.persist(cx);
            }
        }));
        input
    }

    /// A short numeric field beside its label, as the 超时 row does.
    pub(super) fn number_row(
        &self,
        title: &'static str,
        desc: &'static str,
        input: &Entity<TextInput>,
        width: f32,
    ) -> gpui::Div {
        widgets::row(title, desc)
            .child(widgets::control(div().w(px(width)).child((*input).clone())))
    }

    /// Renders an already-computed hit list. The caller reuses the same search
    /// for the header count, so a frame never scans the row registry twice.
    pub(super) fn search_results(
        &self,
        hits: &[&'static RowMeta],
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if hits.is_empty() {
            return widgets::rows(vec![widgets::unsupported_row(
                "没有匹配的配置",
                "换个关键词试试，例如「水印」「快捷键」「日志」。",
            )])
            .into_any_element();
        }
        let mut items: Vec<gpui::AnyElement> = Vec::new();
        for (i, hit) in hits.iter().enumerate() {
            let meta: &'static RowMeta = hit;
            let mut el = widgets::row(meta.title, meta.desc)
                .child(widgets::control(widgets::page_tag(meta.page.title())))
                .id(SharedString::from(format!("hit-{i}")))
                .cursor(CursorStyle::PointingHand)
                .hover(|s| s.bg(widgets::accent_soft()));
            el = el.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| this.go_page(meta.page, window, cx)),
            );
            items.push(el.into_any_element());
        }
        widgets::rows(items).into_any_element()
    }

    pub(super) fn page_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.page {
            Page::General => self.page_general(cx).into_any_element(),
            Page::Screenshot => self.page_screenshot(cx).into_any_element(),
            Page::Annotation => self.page_annotation(cx).into_any_element(),
            Page::Record => self.page_record(cx).into_any_element(),
            Page::History => self.page_history(cx).into_any_element(),
            Page::Appearance => self.page_appearance(cx).into_any_element(),
            Page::Output => self.page_output(cx).into_any_element(),
            Page::Pin => self.page_pin(cx).into_any_element(),
            Page::Hotkey => self.page_hotkey(cx).into_any_element(),
            Page::Translate => self.page_translate(cx).into_any_element(),
            Page::Translation => self.page_translation(cx).into_any_element(),
            Page::Resources => self.page_resources(cx).into_any_element(),
            Page::Data => self.page_data(cx).into_any_element(),
            Page::About => self.page_about(cx).into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_brand_logo_decodes() {
        let decoded =
            image::load_from_memory(include_bytes!("../../../../assets/logo/fastpin.png"))
                .expect("embedded logo decodes");
        assert!(decoded.width() >= 64 && decoded.height() >= 64);
        let logo = brand_logo().expect("brand logo caches");
        let bytes = logo.as_bytes(0).expect("RenderImage carries the frame");
        // Straight-alpha BGRA: the titlebar tile must be transparent at the
        // corner and opaque in the middle, i.e. no white card.
        assert_eq!(bytes[3], 0, "corner alpha");
        assert!(bytes[(32 * 64 + 32) * 4 + 3] > 0, "glyph alpha");
    }
}
