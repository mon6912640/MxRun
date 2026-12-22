use super::*;
use crate::file_mode::{exclusions_for_edit, join_exclusions, split_exclusions};
use crate::{ANYTHING_DOWNLOAD_URL, EVERYTHING_DOWNLOAD_URL, filesearch};

impl MxRunApp {
    /// 文件搜索（`@` 模式）：es.exe / ae.exe 位置与检测、设置指引、噪音排除规则。
    ///
    /// Both were the user's explicit asks on 2026-09-19: "默认排除，可在设置中设置".
    /// The ae.exe fallback and its guide: 2026-10-20 ("es.exe 不行的时候引导下载和设置 ae.exe").
    pub(super) fn render_file_settings(&mut self, ui: &mut egui::Ui) {
        use filesearch::Engine;
        ui.label("输入 @ 和关键词搜索文件");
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
                    None => ("未安装".to_string(), pal().text_dim),
                };
                ui.label(RichText::new(text).size(12.0).color(color))
                    .on_hover_text(
                        path.as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    );
            });
            let verdict = match (&path, &check) {
                (None, _) => None,
                (Some(_), None) if self.settings.tool_check_job.is_some() => {
                    Some(("测试中…".to_string(), pal().text_faint))
                }
                (Some(_), None) => None,
                (Some(_), Some(Ok(msg))) => Some((format!("可用 · {msg}"), pal().ok)),
                (Some(_), Some(Err(why))) => Some((format!("不可用 · {why}"), pal().danger)),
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
                RichText::new("es.exe 用不了，@ 搜索会改用 ae.exe")
                    .size(12.0)
                    .color(pal().ok),
            );
        } else if !es_ok {
            self.render_ae_guide(ui);
        } else {
            ui.collapsing("安装指引", |ui| self.render_ae_guide(ui));
        }

        ui.collapsing("手动指定搜索工具路径", |ui| {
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
        });
        ui.separator();
        ui.add_space(6.0);

        // --- noise exclusions ---
        let enabled = self.file_exclusions_on;
        if toggle(
            ui,
            "排除噪音目录",
            "跳过 node_modules、.git 和临时目录等",
            enabled,
        ) {
            let on = !enabled;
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
        let text = self
            .settings
            .exclusions
            .get_or_insert_with(|| exclusions_for_edit(&self.file_exclusions));
        let resp = ui.add(
            egui::TextEdit::multiline(text)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .font(FontId::monospace(12.0)),
        );
        if resp.changed() {
            let list = split_exclusions(text);
            self.file_exclusions = list.clone();
            self.store
                .set_config("file_exclude", &join_exclusions(&list));
            log_line(&format!("files: exclusions saved ({} entries)", list.len()));
        }
        ui.horizontal(|ui| {
            if ui.button("恢复默认").clicked() {
                self.settings.exclusions = None;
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
                if self.status.contains("正在测试") {
                    self.status.clear();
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
}
