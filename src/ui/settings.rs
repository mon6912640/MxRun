use crate::file_mode::{exclusions_for_edit, join_exclusions, split_exclusions};
use crate::icons::ICON_LOGO_64;
use crate::ui::rows::truncate_chars;
use crate::ui::theme::{
    SYSTEM_LIGHT, THEME_KEY, ThemeChoice, apply_card_style, apply_theme_choice, pal,
};
use crate::{
    ANYTHING_DOWNLOAD_URL, DISCOVERY_KEY, DOWNLOAD_URL, Duration, EVERYTHING_DOWNLOAD_URL, FontId,
    Key, MxRunApp, Ordering, RichText, capture_hotkey, current_exe_path, egui, exe_build_stamp,
    filesearch, integrate, log_line,
};

impl MxRunApp {
    // ---------- settings view ----------

    pub(crate) fn render_settings(&mut self, ui: &mut egui::Ui) {
        // Scrollable: the page keeps growing, and a settings screen whose own
        // "返回" button is below the window edge is a bug (reported 2026-09-17).
        // The wheel and the bar scroll it; dragging scrolls nothing — on a
        // frameless card, dragging anywhere should move the window (see the drag
        // handle in `eframe::App::ui`), which is what AltRun did too.
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            })
            .show(ui, |ui| self.render_settings_body(ui));
    }

    /// The app mark for the settings page: uploaded the first time that page is
    /// drawn, then reused (a per-frame `load_texture` would re-upload 16 KB each
    /// time).
    pub(crate) fn logo_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        self.logo
            .get_or_insert_with(|| {
                let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], ICON_LOGO_64);
                ctx.load_texture("mxrun-logo", image, egui::TextureOptions::LINEAR)
            })
            .id()
    }

    fn render_settings_body(&mut self, ui: &mut egui::Ui) {
        // The mark sits where the user looks for "which program is this / which
        // build is it" — the same place the version line lives.
        let logo = self.logo_texture(ui.ctx());
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(egui::load::SizedTexture::new(
                logo,
                egui::vec2(30.0, 30.0),
            )));
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.heading(RichText::new("设置").size(20.0));
                // Which build is running — the answer to "did my fix actually take?".
                ui.label(
                    RichText::new(format!(
                        "MxRun {} · 构建时间：{}",
                        env!("CARGO_PKG_VERSION"),
                        exe_build_stamp()
                    ))
                    .size(11.0)
                    .color(pal().text_faint),
                );
            });
        });
        ui.add_space(12.0);

        // --- hotkey row ---
        ui.horizontal(|ui| {
            ui.label(RichText::new("呼出快捷键").size(15.0));
            ui.add_space(12.0);

            let display = if self.settings.capturing_hotkey {
                "请按下新的快捷键…  (Esc 取消)".to_string()
            } else {
                self.settings
                    .pending_hotkey
                    .clone()
                    .unwrap_or_else(|| self.hotkey_str.clone())
            };
            ui.label(RichText::new(display).size(15.0).color(pal().accent));
        });
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            if !self.settings.capturing_hotkey {
                if ui.button("重新设置（点击后按下新组合键）").clicked() {
                    self.settings.capturing_hotkey = true;
                    self.settings.pending_hotkey = None;
                }
                if let Some(pending) = self.settings.pending_hotkey.clone() {
                    if ui.button("保存").clicked() {
                        self.apply_hotkey(&pending);
                        self.settings.pending_hotkey = None;
                    }
                    if ui.button("取消").clicked() {
                        self.settings.pending_hotkey = None;
                    }
                }
            }
        });

        // capture input while listening
        if self.settings.capturing_hotkey {
            if ui.ctx().input(|i| i.key_pressed(Key::Escape)) {
                self.settings.capturing_hotkey = false;
            } else if let Some(captured) = capture_hotkey(ui.ctx()) {
                self.settings.capturing_hotkey = false;
                self.settings.pending_hotkey = Some(captured);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "支持修饰键组合：Alt / Ctrl / Shift + F1-F12、字母、数字、Space、Tab\n\
                           保存后立即生效，无需重启；如组合键被其他程序占用会提示注册失败。",
            )
            .size(12.0)
            .color(pal().text_dim),
        );

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        self.render_theme_settings(ui);

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        self.render_file_settings(ui);

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        self.render_discovery_settings(ui);

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        self.render_integration(ui);

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        self.render_about(ui);

        ui.add_space(16.0);
        if ui.button("返回 (Esc)").clicked() {
            self.settings.visible = false;
            self.settings.capturing_hotkey = false;
            self.settings.pending_hotkey = None;
            self.reset_status();
        }
    }

    /// 关于：版本从哪来、在哪下载。
    ///
    /// Deliberately at the very bottom: the address is reference material, not a
    /// setting. The version line at the top already says *which* build this is;
    /// this says *where to get the next one*.
    fn render_about(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("关于").size(15.0));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("下载地址").size(13.0));
            ui.add_space(8.0);
            let link = ui.add(
                egui::Label::new(RichText::new(DOWNLOAD_URL).size(12.0).color(pal().accent))
                    .sense(egui::Sense::click()),
            );
            if link.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if link.on_hover_text("点击在浏览器里打开").clicked() {
                match open::that(DOWNLOAD_URL) {
                    Ok(()) => {
                        log_line("about: opened the download url");
                        self.status = "已在浏览器打开下载地址".to_string();
                    }
                    Err(e) => {
                        log_line(&format!("about: open url failed: {e}"));
                        self.status = format!("打不开浏览器：{e}");
                    }
                }
            }
            // A deliberate target: the stock button is ~34×18, a small thing to
            // hit right next to a long link (measured 2026-10-17 — an automated
            // click aimed at the button landed on the link instead).
            let copy = ui.add(
                egui::Button::new(RichText::new("复制").size(12.0))
                    .min_size(egui::vec2(52.0, 20.0)),
            );
            if copy.clicked() {
                ui.ctx().copy_text(DOWNLOAD_URL.to_string());
                log_line("about: copied the download url");
                self.status = "已复制下载地址".to_string();
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new("便携包只在这个仓库的 Releases 页发布，没有其他分发渠道。")
                .size(11.0)
                .color(pal().text_faint),
        );
    }

    /// Auto-discovery (P0-4) in the settings page.
    /// 文件搜索（`@` 模式）：es.exe / ae.exe 位置与检测、设置指引、噪音排除规则。
    ///
    /// Both were the user's explicit asks on 2026-09-19: "默认排除，可在设置中设置".
    /// The ae.exe fallback and its guide: 2026-10-20 ("es.exe 不行的时候引导下载和设置 ae.exe").
    fn render_file_settings(&mut self, ui: &mut egui::Ui) {
        use filesearch::Engine;
        ui.label(RichText::new("文件搜索（@）").size(15.0));
        ui.add_space(4.0);
        ui.label(
            RichText::new("优先用 Everything 的 es.exe；es.exe 找不到或调用失败时，自动改用 anything 的 ae.exe")
                .size(11.0)
                .color(pal().text_faint),
        );
        ui.add_space(6.0);

        // The first look at this page tests both tools, so the guide below is
        // based on "does it search", not just "is the file there".
        if self.settings.tool_checks.is_empty()
            && self.settings.tool_check_job.is_none()
            && self.search_tools.any()
        {
            self.start_tool_check(ui.ctx());
        }
        self.poll_tool_check(ui.ctx());

        // --- one row per tool: where it is, and whether it answers ---
        for engine in [Engine::Es, Engine::Ae] {
            let path = self.search_tools.path(engine).cloned();
            let check = self
                .settings
                .tool_checks
                .iter()
                .find(|(e, _)| *e == engine)
                .map(|(_, r)| r.clone());
            ui.horizontal(|ui| {
                ui.add_sized(
                    [52.0, 18.0],
                    egui::Label::new(RichText::new(engine.exe_name()).size(13.0)),
                );
                let (text, color) = match &path {
                    Some(p) => (truncate_chars(&p.display().to_string(), 58), pal().text_dim),
                    None => ("未找到".to_string(), pal().danger),
                };
                ui.label(RichText::new(text).size(12.0).color(color));
            });
            let verdict = match (&path, &check) {
                (None, _) => None,
                (Some(_), None) if self.settings.tool_check_job.is_some() => {
                    Some(("测试中…".to_string(), pal().text_faint))
                }
                (Some(_), None) => None,
                (Some(_), Some(Ok(msg))) => Some((format!("✓ {msg}"), pal().ok)),
                (Some(_), Some(Err(why))) => Some((format!("✗ {why}"), pal().danger)),
            };
            if let Some((text, color)) = verdict {
                ui.horizontal(|ui| {
                    ui.add_space(60.0);
                    ui.label(
                        RichText::new(truncate_chars(&text, 90))
                            .size(11.0)
                            .color(color),
                    );
                });
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let busy = self.settings.tool_check_job.is_some();
            if ui
                .add_enabled(!busy, egui::Button::new("重新检测并测试"))
                .clicked()
            {
                self.rediscover_tools();
                self.start_tool_check(ui.ctx());
                self.status = match (&self.search_tools.es, &self.search_tools.ae) {
                    (None, None) => "仍未找到 es.exe 或 ae.exe —— 按下面的指引装一个".to_string(),
                    _ => "已重新检测，正在测试…".to_string(),
                };
            }
        });

        // --- the guide: shown while es.exe cannot search and ae.exe is not
        // ready to stand in for it ---
        let works = |engine: Engine| {
            self.search_tools.path(engine).is_some()
                && !matches!(
                    self.settings.tool_checks.iter().find(|(e, _)| *e == engine),
                    Some((_, Err(_)))
                )
        };
        let es_ok = works(Engine::Es);
        let ae_ok = works(Engine::Ae);
        ui.add_space(8.0);
        if !es_ok && ae_ok {
            ui.label(
                RichText::new("es.exe 用不了，@ 搜索会改用 ae.exe ✓")
                    .size(12.0)
                    .color(pal().ok),
            );
        } else if !es_ok {
            self.render_ae_guide(ui);
        }

        // --- manual paths ---
        ui.add_space(8.0);
        ui.label(
            RichText::new("也可以手动指定路径（粘贴 exe 或所在文件夹，回车生效）：")
                .size(11.0)
                .color(pal().text_faint),
        );
        self.render_tool_path_input(
            ui,
            Engine::Es,
            "es_path",
            "例如 C:\\Program Files\\Everything\\es.exe",
        );
        self.render_tool_path_input(
            ui,
            Engine::Ae,
            "ae_path",
            "例如 D:\\Tools\\anything\\ae.exe",
        );

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        // --- noise exclusions ---
        let mut on = self.file_exclusions_on;
        if ui
            .checkbox(
                &mut on,
                RichText::new("排除噪音目录（node_modules、.git、临时目录…）").size(13.0),
            )
            .changed()
        {
            self.file_exclusions_on = on;
            self.store
                .set_config("file_exclude_on", if on { "1" } else { "0" });
            log_line(&format!("files: exclusions_on={on}"));
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new("一行一条路径片段（大小写不敏感，命中整条路径即排除）：")
                .size(11.0)
                .color(pal().text_faint),
        );
        let mut text = exclusions_for_edit(&self.file_exclusions);
        let resp = ui.add(
            egui::TextEdit::multiline(&mut text)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .font(FontId::monospace(12.0)),
        );
        ui.horizontal(|ui| {
            if resp.lost_focus() {
                let list = split_exclusions(&text);
                self.file_exclusions = list.clone();
                self.store
                    .set_config("file_exclude", &join_exclusions(&list));
                log_line(&format!("files: exclusions saved ({} entries)", list.len()));
            }
            if ui.button("恢复默认").clicked() {
                self.file_exclusions = filesearch::DEFAULT_EXCLUSIONS
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                self.store
                    .set_config("file_exclude", &join_exclusions(&self.file_exclusions));
                self.status = "已恢复默认排除规则".to_string();
            }
            ui.label(
                RichText::new("改动在下次搜索时生效")
                    .size(11.0)
                    .color(pal().text_faint),
            );
        });
    }

    /// Re-run discovery for both tools from the configured paths.
    fn rediscover_tools(&mut self) {
        self.search_tools = filesearch::SearchTools::discover(
            self.store.get_config("es_path").as_deref(),
            self.store.get_config("ae_path").as_deref(),
        );
        log_line(&format!("files: tools detect -> {:?}", self.search_tools));
    }

    /// Test every tool found, off the UI thread (a broken es.exe can take the
    /// whole 2 s timeout to say so).
    fn start_tool_check(&mut self, ctx: &egui::Context) {
        let tools = self.search_tools.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            for engine in [filesearch::Engine::Es, filesearch::Engine::Ae] {
                if let Some(path) = tools.path(engine) {
                    out.push((engine, filesearch::probe(engine, path)));
                }
            }
            let _ = tx.send(out);
            ctx.request_repaint();
        });
        self.settings.tool_checks.clear();
        self.settings.tool_check_job = Some(rx);
    }

    fn poll_tool_check(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.settings.tool_check_job else {
            return;
        };
        match rx.try_recv() {
            Ok(checks) => {
                for (engine, verdict) in &checks {
                    log_line(&format!(
                        "files: check {} -> {:?}",
                        engine.exe_name(),
                        verdict
                    ));
                }
                self.settings.tool_checks = checks;
                self.settings.tool_check_job = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // egui idles without input; keep frames coming until the answer lands.
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.settings.tool_check_job = None;
            }
        }
    }

    /// Step-by-step guide to setting up ae.exe, for when es.exe cannot search.
    fn render_ae_guide(&mut self, ui: &mut egui::Ui) {
        let es_found = self.search_tools.es.is_some();
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let headline = if es_found {
                    "es.exe 用不了（多半是 Everything 没在运行）？可以改用 anything 的 ae.exe"
                } else {
                    "没有 es.exe？可以改用 anything 的 ae.exe"
                };
                ui.label(RichText::new(headline).size(13.0).color(pal().text));
                ui.label(
                    RichText::new("anything 是类似 Everything 的文件名搜索，不需要管理员权限、不用安装，适合内网/离线机器")
                        .size(11.0)
                        .color(pal().text_faint),
                );
                ui.add_space(6.0);

                ui.label(RichText::new("① 下载 anything 便携版（zip 里有 anything.exe 和 ae.exe）：").size(12.0).color(pal().text_dim));
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    self.render_link(ui, ANYTHING_DOWNLOAD_URL);
                });
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("内网机器：在能上网的电脑上下载，再把 zip 拷过去")
                            .size(11.0)
                            .color(pal().text_faint),
                    );
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("② 解压到任意文件夹（如 D:\\Tools\\anything），双击 anything.exe 运行")
                        .size(12.0)
                        .color(pal().text_dim),
                );
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("第一次运行会建索引，每个盘扫完就能搜；建议在它的“文件 → 开机自动启动”里勾上，让它常驻")
                            .size(11.0)
                            .color(pal().text_faint),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("③ 回来点").size(12.0).color(pal().text_dim));
                    let busy = self.settings.tool_check_job.is_some();
                    if ui
                        .add_enabled(!busy, egui::Button::new("重新检测并测试"))
                        .clicked()
                    {
                        self.rediscover_tools();
                        self.start_tool_check(ui.ctx());
                        self.status = match &self.search_tools.ae {
                            Some(p) => format!("找到 ae.exe：{}，正在测试…", p.display()),
                            None => "还没找到 ae.exe —— anything 在运行吗？也可以在下面手动指定".to_string(),
                        };
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("anything 在运行时会自动找到它旁边的 ae.exe；没找到就在下面填 ae.exe 的路径")
                            .size(11.0)
                            .color(pal().text_faint),
                    );
                });

                ui.add_space(8.0);
                ui.label(
                    RichText::new(if es_found {
                        "想继续用 Everything：先把 Everything 本身运行起来，es.exe 只是它的命令行接口"
                    } else {
                        "想用 Everything：装好 Everything 并运行，再下载它单独提供的命令行工具 es.exe（ES-*.zip）"
                    })
                    .size(11.0)
                    .color(pal().text_faint),
                );
                if !es_found {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        self.render_link(ui, EVERYTHING_DOWNLOAD_URL);
                    });
                }
            });
    }

    /// A clickable URL that opens in the browser.
    fn render_link(&mut self, ui: &mut egui::Ui, url: &str) {
        let link = ui.add(
            egui::Label::new(RichText::new(url).size(12.0).color(pal().accent))
                .sense(egui::Sense::click()),
        );
        if link.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if link.on_hover_text("点击在浏览器里打开").clicked() {
            match open::that(url) {
                Ok(()) => {
                    log_line(&format!("settings: opened {url}"));
                    self.status = "已在浏览器打开下载页".to_string();
                }
                Err(e) => {
                    log_line(&format!("settings: open {url} failed: {e}"));
                    self.status = format!("打不开浏览器：{e}");
                }
            }
        }
    }

    /// The manual-path box for one tool. The text lives in `self`, not in a
    /// fresh read of the config each frame, so typing and pasting survive the
    /// next repaint.
    fn render_tool_path_input(
        &mut self,
        ui: &mut egui::Ui,
        engine: filesearch::Engine,
        key: &str,
        hint: &str,
    ) {
        let configured = self.store.get_config(key).unwrap_or_default().to_string();
        ui.horizontal(|ui| {
            ui.add_sized(
                [52.0, 18.0],
                egui::Label::new(
                    RichText::new(engine.exe_name())
                        .size(12.0)
                        .color(pal().text_dim),
                ),
            );
            let edit = match engine {
                filesearch::Engine::Es => &mut self.settings.es_path_edit,
                filesearch::Engine::Ae => &mut self.settings.ae_path_edit,
            };
            let resp = ui.add(
                egui::TextEdit::singleline(edit)
                    .hint_text(hint)
                    .desired_width(360.0),
            );
            let mut apply: Option<String> = None;
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                apply = Some(edit.trim().to_string());
            }
            if !configured.is_empty() && ui.button("清除").clicked() {
                apply = Some(String::new());
            }
            if let Some(value) = apply {
                self.store.set_config(key, &value);
                match engine {
                    filesearch::Engine::Es => self.settings.es_path_edit = value.clone(),
                    filesearch::Engine::Ae => self.settings.ae_path_edit = value.clone(),
                }
                let found = filesearch::discover_engine(engine, Some(&value));
                let name = engine.exe_name();
                self.status = match (&found, value.is_empty()) {
                    (_, true) => format!("已清除 {name} 的指定路径，改回自动检测"),
                    (Some(p), false) => format!("已指定 {name}：{}，正在测试…", p.display()),
                    (None, false) => format!("这个路径下没有 {name}：{value}"),
                };
                log_line(&format!(
                    "files: {key} configured {:?} -> {:?}",
                    value, found
                ));
                self.search_tools.set(engine, found);
                self.start_tool_check(ui.ctx());
            }
        });
    }

    /// 外观：主题选择（跟随系统 / 深色 / 浅色）。
    fn render_theme_settings(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("外观").size(15.0));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let mut picked = self.theme;
            for choice in [ThemeChoice::System, ThemeChoice::Dark, ThemeChoice::Light] {
                if ui
                    .selectable_label(
                        self.theme == choice,
                        RichText::new(choice.label()).size(13.0),
                    )
                    .clicked()
                {
                    picked = choice;
                }
            }
            if picked != self.theme {
                self.theme = picked;
                self.store.set_config(THEME_KEY, picked.as_str());
                // Apply right away so the click is visibly instant — including
                // the choice's effect on egui's own widgets.
                apply_theme_choice(self.theme);
                apply_card_style(ui.ctx());
                log_line(&format!("theme: {}", picked.as_str()));
                // The selectable labels keep egui's *old* visuals for the rest
                // of this frame; one more frame paints the new theme.
                ui.ctx().request_repaint();
            }
        });
        ui.add_space(4.0);
        let hint = match self.theme {
            ThemeChoice::System => {
                if SYSTEM_LIGHT.load(Ordering::Relaxed) {
                    "跟随系统（系统当前为浅色）"
                } else {
                    "跟随系统（系统当前为深色）"
                }
            }
            ThemeChoice::Dark => "固定深色",
            ThemeChoice::Light => "固定浅色",
        };
        ui.label(RichText::new(hint).size(12.0).color(pal().text_dim));
    }

    /// 自动发现：开关 + 现在扫一次 + 上次扫描结果。
    fn render_discovery_settings(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("自动发现").size(15.0));
        ui.add_space(6.0);

        let mut on = self.store.get_config(DISCOVERY_KEY).as_deref() != Some("0");
        let running = self.discovery.lock().map(|g| g.running).unwrap_or(false);

        if ui
            .checkbox(
                &mut on,
                RichText::new("自动扫描开始菜单（新装的软件自动进列表）").size(13.0),
            )
            .changed()
        {
            self.store
                .set_config(DISCOVERY_KEY, if on { "1" } else { "0" });
            self.discovery_pending = on.then_some(false);
            self.status = if on {
                "已开启自动发现，稍后会扫一次".into()
            } else {
                "已关闭自动发现（已发现的条目仍留在列表里）".to_string()
            };
            log_line(&format!("discover: switched {on}"));
        }

        ui.horizontal(|ui| {
            if ui.button("现在扫一次").clicked() {
                self.discovery_pending = Some(true);
                self.status = "正在扫描开始菜单…".into();
            }
            if running {
                ui.label(RichText::new("扫描中…").size(12.0).color(pal().text_dim));
            }
        });

        let note = if self.discovery_note.is_empty() {
            "还没扫过。扫描在后台进行，不影响呼出和搜索速度。".to_string()
        } else {
            self.discovery_note.clone()
        };
        ui.label(RichText::new(note).size(12.0).color(pal().text_dim));
        ui.label(
            RichText::new(
                "只扫开始菜单里的程序（跳过卸载程序、帮助文档和网页快捷方式），\
                 按真实程序路径去重——你自己手工加过的条目不会被覆盖。\
                 不想要的可以在「快捷项管理」里删掉，删过的不会再被扫回来。",
            )
            .size(12.0)
            .color(pal().text_dim),
        );
    }

    /// The two ways to get things *into* MxRun from Explorer.
    ///
    /// AltRun had only the SendTo shortcut (its shell-menu code was never
    /// called from anywhere — `docs/AltRun交互规格.md` §11). Both are opt-in
    /// buttons rather than something done behind the user's back at startup:
    /// writing to the registry and to the SendTo folder is visible surgery on
    /// their system.
    fn render_integration(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("右键集成").size(15.0));
        ui.add_space(6.0);

        // --- start with Windows (portable-friendly, HKCU, no admin) ---
        let autostart = integrate::autostart_enabled();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if autostart {
                    "✓ 开机自动启动（静默进托盘）"
                } else {
                    "· 未设置开机自启"
                })
                .size(13.0)
                .color(if autostart { pal().ok } else { pal().text_dim }),
            );
            if ui
                .button(if autostart {
                    "关闭自启"
                } else {
                    "开机自启"
                })
                .clicked()
            {
                let outcome = if autostart {
                    integrate::disable_autostart()
                } else {
                    match current_exe_path() {
                        Some(exe) => integrate::enable_autostart(&exe),
                        None => Err("找不到自身路径".to_string()),
                    }
                };
                self.status = match outcome {
                    Ok(()) => {
                        log_line(&format!("autostart: now enabled={}", !autostart));
                        if autostart {
                            "已关闭开机自启".into()
                        } else {
                            "已设置开机自启（登录后静默进托盘）".to_string()
                        }
                    }
                    Err(e) => {
                        log_line(&format!("autostart: failed: {e}"));
                        format!("操作失败：{e}")
                    }
                };
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "写在 HKCU 下，不需要管理员；便携版把文件夹搬走后，下次启动会自动改写指向新路径。",
            )
            .size(11.0)
            .color(pal().text_faint),
        );
        ui.add_space(10.0);

        let sendto = integrate::sendto_installed();
        let menu = integrate::shell_menu_installed();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if sendto {
                    "✓ 已加入「发送到」菜单"
                } else {
                    "· 未加入「发送到」菜单"
                })
                .size(13.0)
                .color(if sendto { pal().ok } else { pal().text_dim }),
            );
            if ui.button(if sendto { "移除" } else { "加入" }).clicked() {
                let outcome = if sendto {
                    integrate::uninstall_sendto()
                } else {
                    integrate::install_sendto().map(|_| ())
                };
                self.status = match outcome {
                    Ok(()) => {
                        log_line(&format!("integration: sendto now installed={}", !sendto));
                        // Touching the switch is an answer to the first-run
                        // question, whichever way it went.
                        integrate::mark_integration_asked();
                        if sendto {
                            "已从「发送到」菜单移除".into()
                        } else {
                            "已加入「发送到」菜单".to_string()
                        }
                    }
                    Err(e) => {
                        log_line(&format!("integration: sendto failed: {e}"));
                        format!("操作失败：{e}")
                    }
                };
            }
        });

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if menu {
                    "✓ 已注册文件和目录右键菜单"
                } else {
                    "· 未注册右键菜单"
                })
                .size(13.0)
                .color(if menu { pal().ok } else { pal().text_dim }),
            );
            if ui.button(if menu { "移除" } else { "注册" }).clicked() {
                let outcome = if menu {
                    integrate::uninstall_shell_menu().map(|_| 0)
                } else {
                    integrate::install_shell_menu()
                };
                self.status = match outcome {
                    Ok(n) => {
                        log_line(&format!("integration: shell menu now installed={}", !menu));
                        integrate::mark_integration_asked();
                        if menu {
                            "已移除右键菜单".into()
                        } else {
                            format!("已注册 {n} 处右键菜单（文件 / 目录 / 目录空白处）")
                        }
                    }
                    Err(e) => {
                        log_line(&format!("integration: shell menu failed: {e}"));
                        format!("注册失败：{e}")
                    }
                };
            }
        });

        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "两种方式都只会调起一个小确认框，主窗口不会弹出来打扰你。\n\
                           右键菜单写在 HKCU 下，不需要管理员权限。",
            )
            .size(12.0)
            .color(pal().text_dim),
        );
    }
}
