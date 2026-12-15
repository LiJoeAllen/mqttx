//! 用户动作：连接/订阅/预设/变量/设置等状态写操作，与连接表单的打开。

use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::{h_flex, notification::Notification};
use gpui_kit::{Context, Window, div, px};

use crate::aliyun::AliyunPreset;
use crate::model::{
    AppSettings, ConnectionConfig, ConnectionStatus, GlobalVariable, PublishParams, PublishPreset,
    Subscription,
};
use crate::ui::IconName;
use crate::ui::{connection_form::ConnectionForm, connection_view::ConnectionView};

use super::*;
use crate::ui::i18n;

impl MqttXApp {
    pub fn save_connection(&mut self, cfg: ConnectionConfig) {
        if let Some(slot) = self.connections.iter_mut().find(|c| c.id == cfg.id) {
            *slot = cfg;
        } else {
            self.connections.push(cfg);
        }
        self.storage.save_connections(&self.connections);
        self.normalize_group_filter();
    }

    pub fn duplicate_connection(&mut self, id: &str) {
        let Some(src) = self.connections.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        let mut copy = src;
        copy.id = uuid::Uuid::new_v4().to_string();
        copy.name = i18n::tf("sidebar.dup_suffix", &[("name", &copy.name)]);
        copy.client_id = format!("mqttx_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        self.connections.push(copy);
        self.storage.save_connections(&self.connections);
    }

    /// 分组被改名/删除后过滤器可能悬空（列表恒空），在数据变更的 action
    /// 路径复位到「全部」；render 只读，不做突变。
    fn normalize_group_filter(&mut self) {
        if let GroupFilter::Named(name) = &self.group_filter
            && !self
                .connections
                .iter()
                .any(|c| c.group.as_deref().map(str::trim) == Some(name.as_str()))
        {
            self.group_filter = GroupFilter::All;
        }
    }

    pub fn delete_connection(&mut self, id: &str, cx: &mut Context<Self>) {
        self.engine.close(id, false);
        self.connections.retain(|c| c.id != id);
        self.subscriptions.retain(|s| s.connection_id != id);
        self.clear_messages(id);
        self.statuses.remove(id);
        self.errors.remove(id);
        self.views.remove(id);
        self.open_tabs.retain(|t| t != id);
        if self.active_tab.as_deref() == Some(id) {
            self.active_tab = self.open_tabs.last().cloned();
        }
        self.storage.save_connections(&self.connections);
        self.storage.save_subscriptions(&self.subscriptions);
        self.normalize_group_filter();
        self.persist_ui_state();
        cx.notify();
    }

    pub fn toggle_connection(&self, cfg: &ConnectionConfig) {
        // Connecting 期间 is_connected 恒为 false：防抖，双击/误触不会
        // 并发两次 connect（会互相顶掉句柄并在 broker 侧形成重连风暴）
        if self.statuses.get(&cfg.id) == Some(&ConnectionStatus::Connecting) {
            return;
        }
        if self.engine.is_connected(&cfg.id) {
            self.engine.close(&cfg.id, true);
        } else {
            // 遗嘱支持 {{变量}}：对副本注入，保存的配置仍为模板原文
            let mut cfg = cfg.clone();
            crate::model::render_will_templates(&mut cfg, &self.variables);
            self.engine.connect(cfg);
        }
    }

    /// 打开的标签数（资源监控展示用）。
    pub fn open_tab_count(&self) -> usize {
        self.open_tabs.len()
    }

    pub fn open_tab(&mut self, conn_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open_tabs.iter().any(|t| t == conn_id) {
            self.open_tabs.push(conn_id.to_string());
            let weak = cx.entity().downgrade();
            let engine = self.engine.clone();
            let view =
                cx.new(|cx| ConnectionView::new(conn_id.to_string(), weak, engine, window, cx));
            self.views.insert(conn_id.to_string(), view);
        }
        self.active_tab = Some(conn_id.to_string());
        self.persist_ui_state();
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        self.open_tabs.retain(|t| t != id);
        self.views.remove(id);
        if self.active_tab.as_deref() == Some(id) {
            self.active_tab = self.open_tabs.last().cloned();
        }
        self.persist_ui_state();
        cx.notify();
    }

    /// 把当前打开的标签页与窗口帧写入 ui-state.json，重启后恢复工作区。
    /// 供标签页切换与窗口帧防抖泵（mod.rs）调用。
    pub(super) fn persist_ui_state(&self) {
        self.storage.save_ui_state(&UiState {
            open_tabs: self.open_tabs.clone(),
            active_tab: self.active_tab.clone(),
            sidebar_collapsed: self.sidebar_collapsed,
            window: self.last_window_frame,
            sidebar_width: Some(self.sidebar_width),
            subs_width: Some(self.subs_width),
            detail_width: Some(self.detail_width),
            presets_list_width: Some(self.presets_list_width),
            aliyun_list_width: Some(self.aliyun_list_width),
            message_column_widths: Some(self.message_column_widths.to_vec()),
        });
    }

    pub(crate) fn subs_width(&self) -> f32 {
        self.subs_width
    }

    pub(crate) fn detail_width(&self) -> f32 {
        self.detail_width
    }

    pub(crate) fn presets_list_width(&self) -> f32 {
        self.presets_list_width
    }

    pub(crate) fn aliyun_list_width(&self) -> f32 {
        self.aliyun_list_width
    }

    pub(crate) fn message_column_widths(&self) -> [f32; 6] {
        self.message_column_widths
    }

    pub(crate) fn set_message_column_widths(&mut self, widths: [f32; 6]) {
        for (i, slot) in self.message_column_widths.iter_mut().enumerate() {
            *slot = clamp_width(
                Some(widths[i]),
                MESSAGE_COLUMN_WIDTHS_DEFAULT[i],
                MESSAGE_COLUMN_WIDTHS_MIN[i],
                MESSAGE_COLUMN_WIDTHS_MAX[i],
            );
        }
        self.persist_ui_state();
    }

    pub(crate) fn set_sidebar_width(&mut self, width: f32) {
        self.sidebar_width = clamp_width(
            Some(width),
            SIDEBAR_WIDTH_DEFAULT,
            SIDEBAR_WIDTH_MIN,
            SIDEBAR_WIDTH_MAX,
        );
        self.persist_ui_state();
    }

    pub(crate) fn set_subs_width(&mut self, width: f32) {
        self.subs_width = clamp_width(
            Some(width),
            SUBS_WIDTH_DEFAULT,
            SUBS_WIDTH_MIN,
            SUBS_WIDTH_MAX,
        );
        self.persist_ui_state();
    }

    pub(crate) fn set_detail_width(&mut self, width: f32) {
        self.detail_width = clamp_width(
            Some(width),
            DETAIL_WIDTH_DEFAULT,
            DETAIL_WIDTH_MIN,
            DETAIL_WIDTH_MAX,
        );
        self.persist_ui_state();
    }

    pub(crate) fn set_presets_list_width(&mut self, width: f32) {
        self.presets_list_width = clamp_width(
            Some(width),
            PRESETS_LIST_WIDTH_DEFAULT,
            PRESETS_LIST_WIDTH_MIN,
            PRESETS_LIST_WIDTH_MAX,
        );
        self.persist_ui_state();
    }

    pub(crate) fn set_aliyun_list_width(&mut self, width: f32) {
        self.aliyun_list_width = clamp_width(
            Some(width),
            ALIYUN_LIST_WIDTH_DEFAULT,
            ALIYUN_LIST_WIDTH_MIN,
            ALIYUN_LIST_WIDTH_MAX,
        );
        self.persist_ui_state();
    }

    /// 一键创建并连接公共 broker（broker.emqx.io）：
    /// 新用户零配置即可体验完整的连接-订阅-收发链路。
    /// 欢迎页在关闭标签后会再次露出入口，按 host:port+transport 复用已有
    /// 连接（不按 name：名称随界面语言变化），避免堆积同名连接。
    pub fn quick_start_public(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self
            .connections
            .iter()
            .find(|c| {
                c.host == "broker.emqx.io"
                    && c.port == 1883
                    && c.transport == crate::model::TransportKind::Tcp
            })
            .cloned();
        if let Some(existing) = existing {
            let id = existing.id.clone();
            self.open_tab(&id, window, cx);
            if !self.engine.is_connected(&id) {
                let mut cfg = existing;
                // 遗嘱 {{变量}} 按当前全局变量求值（与 toggle_connection 一致）
                crate::model::render_will_templates(&mut cfg, &self.variables);
                self.engine.connect(cfg);
            }
            cx.notify();
            return;
        }
        let mut cfg = ConnectionConfig::with_public(
            i18n::t("quick.public_name"),
            "broker.emqx.io",
            1883,
            crate::model::TransportKind::Tcp,
        );
        self.save_connection(cfg.clone());
        self.open_tab(&cfg.id, window, cx);
        // 遗嘱 {{变量}} 按当前全局变量求值（新连接无遗嘱，保持模板原文逻辑一致）
        crate::model::render_will_templates(&mut cfg, &self.variables);
        self.engine.connect(cfg);
        cx.notify();
    }

    /// 收起/展开连接侧栏抽屉（Ctrl+B 或 rail/标题栏按钮），状态随 ui-state 持久化。
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        self.persist_ui_state();
        cx.notify();
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab：按方向在打开的标签页间循环切换。
    pub fn cycle_tab(&mut self, dir: i32, cx: &mut Context<Self>) {
        if self.open_tabs.is_empty() {
            return;
        }
        let cur = self
            .active_tab
            .as_ref()
            .and_then(|a| self.open_tabs.iter().position(|t| t == a))
            .unwrap_or(0);
        let len = self.open_tabs.len() as i32;
        let next = ((cur as i32 + dir).rem_euclid(len)) as usize;
        self.active_tab = Some(self.open_tabs[next].clone());
        self.persist_ui_state();
        cx.notify();
    }

    // ── 订阅 ──────────────────────────────────────────────────────────────

    pub fn add_subscription(&mut self, sub: Subscription) {
        if !self
            .subscriptions
            .iter()
            .any(|s| s.connection_id == sub.connection_id && s.topic == sub.topic)
        {
            self.subscriptions.push(sub);
            self.storage.save_subscriptions(&self.subscriptions);
        }
    }

    pub fn remove_subscription(&mut self, connection_id: &str, topic: &str) {
        self.engine
            .unsubscribe(connection_id.to_string(), topic.to_string());
        self.subscriptions
            .retain(|s| !(s.connection_id == connection_id && s.topic == topic));
        self.storage.save_subscriptions(&self.subscriptions);
    }

    // ── 变量 / 预设 / 阿里云 / 设置 ──────────────────────────────────────────

    pub fn save_variables(&mut self, vars: Vec<GlobalVariable>) {
        self.variables = vars;
        self.storage.save_variables(&self.variables);
    }

    /// 变量编辑落盘防抖：内存即时生效（预览/发布立刻可用），磁盘写入
    /// 延迟 500ms 节流——连续键入时每个键击都 fsync 一次小文件纯属浪费，
    /// 停顿后才真正落盘。触发经引擎定时器发回 vars 泵完成写盘。
    pub fn persist_variables_soon(&mut self) {
        self.variables_dirty = true;
        self.engine.schedule_debounced(
            std::time::Duration::from_millis(500),
            self.variables_flush_tx.clone(),
        );
    }

    pub fn save_presets(&mut self, presets: Vec<PublishPreset>) {
        self.presets = presets;
        self.storage.save_presets(&self.presets);
    }

    /// 记录预设被套用的时间；选择器按最近使用排序。
    pub fn touch_publish_preset(&mut self, id: &str) {
        if let Some(p) = self.presets.iter_mut().find(|p| p.id == id) {
            p.last_used_at = Some(chrono::Utc::now().timestamp_millis());
            self.storage.save_presets(&self.presets);
        }
    }

    /// 用发布面板当前内容更新已有预设（不新建、不改名）。
    pub fn update_publish_preset(&mut self, id: &str, params: PublishParams) {
        if let Some(p) = self.presets.iter_mut().find(|p| p.id == id) {
            p.params = params;
            p.last_used_at = Some(chrono::Utc::now().timestamp_millis());
            self.storage.save_presets(&self.presets);
        }
    }

    pub fn delete_publish_preset(&mut self, id: &str) {
        self.presets.retain(|p| p.id != id);
        self.storage.save_presets(&self.presets);
    }

    /// CLI/MCP 桥接在窗口内确认后新增预设（GUI 内其余路径走对话框的工作副本，
    /// 经 `save_presets` 整表回写）。
    pub fn add_publish_preset(&mut self, preset: PublishPreset) {
        self.app_log(
            crate::model::LogLevel::Info,
            "preset.created",
            i18n::tf("log.preset.created", &[("name", &preset.name)]),
        );
        self.presets.push(preset);
        self.storage.save_presets(&self.presets);
    }

    pub fn save_aliyun(&mut self, presets: Vec<AliyunPreset>) {
        self.aliyun_presets = presets;
        self.storage.save_aliyun(&self.aliyun_presets);
    }

    pub fn save_settings(
        &mut self,
        settings: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 主题按预设分派："linear" 走外观模式（跟随系统/浅/深），官方捆绑
        // 预设整包应用（自带明暗，apply_config 连 mode 一起生效）；
        // 预设应用失败（未注册/被移除）时回退外观模式
        if settings.theme_preset != crate::ui::app::theme::DEFAULT_PRESET
            && crate::ui::app::theme::apply_theme_preset(&settings.theme_preset, cx)
        {
            // 官方捆绑预设已应用
        } else {
            apply_theme(settings.theme, cx);
        }
        // 材质开关即时生效；上面的主题应用刚重载了实色，按设置补半透明表面色
        let material = settings.translucent_window && crate::platform::supports_mica();
        crate::platform::set_window_material(window, material);
        crate::ui::app::theme::apply_material_tint(cx, material);
        // 语言即时生效（含跟随系统）
        let next_lang = match settings.language {
            crate::model::LanguagePref::Zh => crate::ui::i18n::Lang::Zh,
            crate::model::LanguagePref::En => crate::ui::i18n::Lang::En,
            crate::model::LanguagePref::System => crate::ui::i18n::from_system(),
        };
        // 只有语言真的变了才重建固化文案：纯主题/条数变更不必动各页签的下拉与输入框
        let lang_changed = next_lang != crate::ui::i18n::lang();
        crate::ui::i18n::set_lang(next_lang);
        if lang_changed {
            crate::ui::widgets::refresh_placeholder(
                &self.search,
                i18n::t("sidebar.search"),
                window,
                cx,
            );
            // 先取出句柄再逐个更新，避开 HashMap 借用与 App 可变借用的冲突
            let views: Vec<_> = self.views.values().cloned().collect();
            for view in views {
                view.update(cx, |v, cx| v.refresh_labels(window, cx));
            }
        }
        // 条数上限调小时立即收敛各连接环形缓冲：否则超出的旧记录要等
        // 下一条消息到达才驱逐，内存按旧上限滞留，且那一次 push 会卡帧
        if settings.max_messages != self.settings.max_messages {
            for ring in self.messages.values_mut() {
                ring.trim_to(settings.max_messages);
            }
        }
        self.settings = settings;
        self.storage.save_settings(&self.settings);
        // 桥接开关即时生效：开启失败则回退设置，避免“显示已开启但实际没监听”。
        if self.settings.mcp_bridge_enabled {
            if let Err(e) = self.start_bridge(cx) {
                self.settings.mcp_bridge_enabled = false;
                self.storage.save_settings(&self.settings);
                window.push_notification(
                    Notification::error(i18n::tf("settings.mcp_bridge_failed", &[("e", &e)])),
                    cx,
                );
            }
        } else {
            self.stop_bridge();
        }
        // 预设切换/主题变更后强制整窗重画，避免未损坏区域滞留旧主题像素
        window.refresh();
    }

    pub fn open_connection_form(
        &mut self,
        edit: Option<ConnectionConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let app = cx.entity().downgrade();
        let engine = self.engine.clone();
        // 表单的分组下拉需要现有分组列表（去重、排序）
        let mut groups: Vec<String> = self
            .connections
            .iter()
            .filter_map(|c| c.group.as_ref().map(|g| g.trim().to_string()))
            .filter(|g| !g.is_empty())
            .collect();
        groups.sort();
        groups.dedup();
        let form = cx.new(|cx| ConnectionForm::new(engine, edit, groups, window, cx));
        window.open_dialog(cx, move |dialog, _, cx| {
            let form_ok = form.clone();
            let form_test = form.clone();
            let form_cancel = form.clone();
            let form_esc = form.clone();
            let app_ok = app.clone();
            let testing = form_test.read(cx).is_testing();
            dialog
                .w(px(680.))
                .title(i18n::t("form.title"))
                // 未保存保护：右上角关闭图标与点击遮罩都会绕过 footer 的取消确认，
                // 对 20+ 字段的表单误触代价太高，直接移除这两条关闭路径
                .close_button(false)
                .overlay_closable(false)
                // 对话框级取消（Esc 的 Cancel 动作）与 footer「取消」同一套检查：
                // 焦点在 footer 按钮上时按键事件不经过表单正文的 key-down 拦截器，
                // 必须在这里兜住，否则已修改的表单会被直接丢弃
                .on_cancel(move |_, window, cx| {
                    if !form_esc.read(cx).is_dirty(cx) {
                        return true; // 无更改，正常关闭
                    }
                    window.open_alert_dialog(cx, move |alert, _, _| {
                        alert
                            .centered()
                            .title(i18n::t("form.unsaved_title"))
                            .description(i18n::t("form.unsaved_body"))
                            .button_props(
                                DialogButtonProps::default()
                                    .ok_text(i18n::t("form.discard"))
                                    .ok_variant(ButtonVariant::Danger)
                                    .show_cancel(true),
                            )
                            .on_ok(move |_, window, cx| {
                                // close_dialog 恒作用于最顶层活动对话框（同步置
                                // closing），连调两次：先关确认框，再关下面的表单
                                window.close_dialog(cx);
                                window.close_dialog(cx);
                                true
                            })
                    });
                    false // 有更改：本次不关闭，等用户确认
                })
                .child(form.clone())
                .footer(
                    h_flex()
                        .gap_2()
                        .w_full()
                        // 测试连接常驻左下角，保存前即可验证配置
                        .child(
                            Button::new("form-test")
                                .icon(if testing {
                                    IconName::LoaderCircle
                                } else {
                                    IconName::PlugZap
                                })
                                .label(if testing {
                                    i18n::t("form.testing")
                                } else {
                                    i18n::t("form.test")
                                })
                                .outline()
                                .loading(testing)
                                .on_click(move |_, window, cx| {
                                    form_test.update(cx, |f, cx| f.run_test(window, cx));
                                }),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("form-cancel")
                                .label(i18n::t("common.cancel"))
                                .outline()
                                .on_click(move |_, window, cx| {
                                    // 无更改直接关；有更改先二次确认，避免一键丢失全部输入
                                    if !form_cancel.read(cx).is_dirty(cx) {
                                        window.close_dialog(cx);
                                        return;
                                    }
                                    window.open_alert_dialog(cx, move |alert, _, _| {
                                        alert
                                            .centered()
                                            .title(i18n::t("form.unsaved_title"))
                                            .description(i18n::t("form.unsaved_body"))
                                            .button_props(
                                                DialogButtonProps::default()
                                                    .ok_text(i18n::t("form.discard"))
                                                    .ok_variant(ButtonVariant::Danger)
                                                    .show_cancel(true),
                                            )
                                            .on_ok(move |_, window, cx| {
                                                // close_dialog 恒作用于最顶层活动对话框
                                                // （同步置 closing），连调两次：
                                                // 先关确认框，再关下面的表单
                                                window.close_dialog(cx);
                                                window.close_dialog(cx);
                                                true
                                            })
                                    });
                                }),
                        )
                        .child(
                            Button::new("form-ok")
                                .label(i18n::t("common.save"))
                                .primary()
                                .on_click(move |_, window, cx| {
                                    let built = form_ok.read(cx).build(cx);
                                    match built {
                                        Ok(cfg) => {
                                            // 已连接的连接改了关键参数，重连后才生效，先算好再保存
                                            let mut stale = false;
                                            let name = cfg.name.clone();
                                            let mut is_new = false;
                                            let win = window.window_handle();
                                            let app_weak = app_ok.clone();
                                            let new_id = cfg.id.clone();
                                            app_ok
                                                .update(cx, |app, cx| {
                                                    let connected = app.statuses.get(&cfg.id)
                                                        == Some(&ConnectionStatus::Connected);
                                                    if connected
                                                        && app
                                                            .connections
                                                            .iter()
                                                            .find(|c| c.id == cfg.id)
                                                            .is_some_and(|old| {
                                                                old.session_params_changed(&cfg)
                                                            })
                                                    {
                                                        stale = true;
                                                    }
                                                    // 保存前判断是否新建（保存后列表里就有了）
                                                    is_new = app
                                                        .connections
                                                        .iter()
                                                        .all(|c| c.id != cfg.id);
                                                    app.save_connection(cfg);
                                                    // 新建的连接保存后直接打开工作区，
                                                    // 省去「去侧栏再点一下」的一步
                                                    if is_new {
                                                        app.open_tab(&new_id, window, cx);
                                                    } else {
                                                        cx.notify();
                                                    }
                                                })
                                                .ok();
                                            // 新建的连接保存后直接打开工作区：open_tab 需要
                                            // 窗口，defer 到当前分发栈之后执行，避免在窗口借用
                                            // 期间重入实体更新
                                            if is_new {
                                                let app2 = app_weak.clone();
                                                let id2 = new_id.clone();
                                                cx.defer(move |cx| {
                                                    let _ = win.update(cx, |_, window, cx| {
                                                        if let Some(app) = app2.upgrade() {
                                                            app.update(cx, |app, cx| {
                                                                app.open_tab(&id2, window, cx)
                                                            });
                                                        }
                                                    });
                                                });
                                            }
                                            window.close_dialog(cx);
                                            window.push_notification(
                                                Notification::success(i18n::tf(
                                                    "conn.saved",
                                                    &[("name", &name)],
                                                )),
                                                cx,
                                            );
                                            if stale {
                                                window.push_notification(
                                                    Notification::info(i18n::t(
                                                        "form.saved_reconnect",
                                                    )),
                                                    cx,
                                                );
                                            }
                                        }
                                        Err(e) => {
                                            // 触发重绘，让字段级红字即时显示（错误已写入表单内部）
                                            form_ok.update(cx, |_, cx| cx.notify());
                                            window.push_notification(Notification::error(e), cx);
                                        }
                                    }
                                }),
                        ),
                )
        });
    }
}
