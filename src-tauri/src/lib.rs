mod board;
mod core;
mod daily;
mod db;
mod login;
mod mcp;
mod mcps;
mod metrics;
mod placar;
mod prompts;
mod resumo;
#[cfg(test)]
mod prompts_golden;
mod remoto;
mod rig;
mod schedule;
mod server;
mod slack;
mod switcher;
mod taskdex;
mod troca;
// Ligado ao sentar/fechar das equipes na fatia 14 (V2.2); até lá só os testes usam.
#[allow(dead_code)]
mod worktree;

use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use tauri::Manager;

static CORE: OnceLock<Arc<core::Core>> = OnceLock::new();

#[tauri::command]
fn connection() -> Value {
    let c = CORE.get().expect("core");
    json!({ "base": format!("http://127.0.0.1:{}", c.port), "token": c.ui_token })
}

#[tauri::command]
fn open_url(url: String) {
    if url.starts_with("https://") {
        std::process::Command::new("/usr/bin/open").arg(url).spawn().ok();
    }
}

/// Painel nativo do Finder (pasta ou arquivo), dentro do próprio app; None se cancelar.
#[tauri::command]
async fn pick_path(app: tauri::AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
        use objc2_foundation::{MainThreadMarker, NSString};
        let Some(mtm) = MainThreadMarker::new() else { return };
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(true);
        panel.setCanCreateDirectories(true);
        panel.setAllowsMultipleSelection(false);
        panel.setMessage(Some(&NSString::from_str("Pasta de trabalho ou arquivo com a tarefa")));
        let path = (panel.runModal() == NSModalResponseOK)
            .then(|| panel.URLs().firstObject().and_then(|u| u.path()).map(|s| s.to_string()))
            .flatten();
        tx.send(path).ok();
    })
    .ok()?;
    rx.await.ok().flatten()
}

/// Painel do Finder para anexar arquivos (vários, sem pasta) ao chat da orquestradora; vazio se cancelar.
#[tauri::command]
async fn pick_anexos(app: tauri::AppHandle) -> Vec<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let enviado = app.run_on_main_thread(move || {
        use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
        use objc2_foundation::{MainThreadMarker, NSString};
        let Some(mtm) = MainThreadMarker::new() else { return };
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(true);
        panel.setMessage(Some(&NSString::from_str("Anexar à conversa com a orquestradora")));
        let mut caminhos = Vec::new();
        if panel.runModal() == NSModalResponseOK {
            let urls = panel.URLs();
            for i in 0..urls.count() {
                if let Some(p) = urls.objectAtIndex(i).path() {
                    caminhos.push(p.to_string());
                }
            }
        }
        tx.send(caminhos).ok();
    });
    if enviado.is_err() {
        return vec![];
    }
    rx.await.unwrap_or_default()
}

/// "Fechar o Maestro?" (pedido do Patrick, 16/11/2026: ele fechava sem querer). Botão vermelho e ⌘Q passam por
/// aqui; Cancelar é o padrão (Return e Esc não fecham). O `quit app` do instalador (AppleEvent) não pergunta: o
/// tao não intercepta o terminate do macOS, então o instalador fecha direto.
fn confirmar_fechar() -> bool {
    use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSApplication};
    use objc2_foundation::{MainThreadMarker, NSString};
    let Some(mtm) = MainThreadMarker::new() else { return true };
    NSApplication::sharedApplication(mtm).activate();
    let alerta = NSAlert::new(mtm);
    alerta.setAlertStyle(NSAlertStyle::Warning);
    alerta.setMessageText(&NSString::from_str("Fechar o Maestro?"));
    alerta.setInformativeText(&NSString::from_str(
        "As cadeiras param até você abrir o Maestro de novo; as sessões voltam sozinhas na reabertura."));
    let cancelar = alerta.addButtonWithTitle(&NSString::from_str("Cancelar"));
    cancelar.setKeyEquivalent(&NSString::from_str("\r"));
    alerta.addButtonWithTitle(&NSString::from_str("Fechar"));
    alerta.runModal() == NSAlertSecondButtonReturn
}

/// Menu do app igual ao padrão do Tauri, com o "Sair" (⌘Q) próprio para passar pela confirmação.
fn menu(h: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem as P, Submenu};
    let sair = MenuItem::with_id(h, "sair", "Sair do Maestro", true, Some("CmdOrCtrl+Q"))?;
    let app = Submenu::with_items(h, "Maestro", true, &[
        &P::about(h, None, None)?, &P::separator(h)?, &P::services(h, None)?, &P::separator(h)?,
        &P::hide(h, None)?, &P::hide_others(h, None)?, &P::show_all(h, None)?, &P::separator(h)?, &sair])?;
    let editar = Submenu::with_items(h, "Editar", true, &[
        &P::undo(h, None)?, &P::redo(h, None)?, &P::separator(h)?,
        &P::cut(h, None)?, &P::copy(h, None)?, &P::paste(h, None)?, &P::select_all(h, None)?])?;
    let ver = Submenu::with_items(h, "Visualizar", true, &[&P::fullscreen(h, None)?])?;
    let janela = Submenu::with_items(h, "Janela", true, &[
        &P::minimize(h, None)?, &P::maximize(h, None)?, &P::separator(h)?, &P::close_window(h, None)?])?;
    Menu::with_items(h, &[&app, &editar, &ver, &janela])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Defesa contra o esgotamento de fds (card): o soft padrão de 256 caía com sessões em uso.
    if let Some((antes, depois)) = core::subir_limite_de_arquivos() {
        eprintln!("[maestro] RLIMIT_NOFILE soft: {antes} -> {depois}");
    }
    let rt: &'static tokio::runtime::Runtime = Box::leak(Box::new(
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime"),
    ));
    let core = core::Core::new(rt.handle().clone());
    CORE.set(core.clone()).ok();
    // O LESSONS.md e os lessons*.md das cadeiras espelham o banco desde o boot (o hook de cada sessão os reinjeta).
    board::regravar_licoes(&core);
    core::sem_token_em_disco(&core.dir);

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![connection, open_url, pick_path, pick_anexos])
        .menu(menu)
        .on_menu_event(|app, ev| {
            if ev.id() == "sair" && confirmar_fechar() {
                app.exit(0);
            }
        })
        .on_window_event(|w, ev| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = ev {
                api.prevent_close();
                if confirmar_fechar() {
                    w.app_handle().exit(0);
                }
            }
        })
        .setup(move |app| {
            let dev_web = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../dist");
            let bundled = app.path().resource_dir().ok().map(|d| d.join("web"));
            let order = if cfg!(debug_assertions) { [Some(dev_web), bundled] } else { [bundled, Some(dev_web)] };
            let web = order.into_iter().flatten().find(|d| d.join("index.html").is_file());
            *core.web_dir.lock().unwrap() = web;
            rt.spawn(server::serve(core.clone()));
            metrics::spawn(core.clone());
            mcps::spawn(core.clone());
            let efeitos = core::efeitos_de_boot(core.isolado);
            if core.isolado {
                eprintln!(
                    "Maestro em modo isolado (MAESTRO_DIR={}, porta {}): sem retomar sessões, agendas, resumo no TaskDex, Slack, switcher nem probe dos MCPs",
                    core.dir.display(), core.port);
            }
            if efeitos.slack {
                slack::spawn(core.clone());
            }
            if efeitos.agendas {
                schedule::spawn(core.clone());
            }
            if efeitos.retomar_sessoes {
                let c = core.clone();
                rt.spawn(async move {
                    // Espera o servidor subir: os hooks das sessões retomadas falam com ele.
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    tokio::task::spawn_blocking(move || c.resume_after_boot()).await.ok();
                });
            }
            let c = core.clone();
            rt.spawn(async move { slack::whoami(&c).await; });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("erro ao rodar o Maestro");
}
