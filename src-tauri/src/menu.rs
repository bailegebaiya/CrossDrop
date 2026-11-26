use tauri::{
    menu::{AboutMetadata, Menu, PredefinedMenuItem as Item, Submenu, WINDOW_SUBMENU_ID},
    AppHandle, Runtime,
};

pub fn chinese<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let application = Submenu::with_items(
        app,
        "CrossDrop",
        true,
        &[
            &Item::about(
                app,
                Some("关于 CrossDrop"),
                Some(AboutMetadata {
                    name: Some("CrossDrop".into()),
                    version: Some(app.package_info().version.to_string()),
                    ..Default::default()
                }),
            )?,
            &Item::separator(app)?,
            &Item::services(app, Some("服务"))?,
            &Item::separator(app)?,
            &Item::hide(app, Some("隐藏 CrossDrop"))?,
            &Item::hide_others(app, Some("隐藏其他应用"))?,
            &Item::show_all(app, Some("显示全部"))?,
            &Item::separator(app)?,
            &Item::quit(app, Some("退出 CrossDrop"))?,
        ],
    )?;
    let file = Submenu::with_items(
        app,
        "文件",
        true,
        &[&Item::close_window(app, Some("关闭窗口"))?],
    )?;
    let edit = Submenu::with_items(
        app,
        "编辑",
        true,
        &[
            &Item::undo(app, Some("撤销"))?,
            &Item::redo(app, Some("重做"))?,
            &Item::separator(app)?,
            &Item::cut(app, Some("剪切"))?,
            &Item::copy(app, Some("复制"))?,
            &Item::paste(app, Some("粘贴"))?,
            &Item::select_all(app, Some("全选"))?,
        ],
    )?;
    let view = Submenu::with_items(
        app,
        "显示",
        true,
        &[&Item::fullscreen(app, Some("切换全屏"))?],
    )?;
    let window = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        "窗口",
        true,
        &[
            &Item::minimize(app, Some("最小化"))?,
            &Item::maximize(app, Some("缩放"))?,
            &Item::separator(app)?,
            &Item::close_window(app, Some("关闭窗口"))?,
        ],
    )?;
    Menu::with_items(app, &[&application, &file, &edit, &view, &window])
}
