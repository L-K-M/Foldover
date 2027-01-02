//! Only a deliberate action enables discovery. The dialog owns a single
//! request loop, so a periodic refresh cannot overtake a pairing decision.
use super::{SOCKET, Window, call, editor, widgets::*};
use adw::{
    ResponseAppearance::{Destructive, Suggested},
    prelude::*,
};
use foldover_client::{self as agent, DeviceId, PeerStatus, ShareId, ShareList};
use gtk::glib;
use std::{rc::Rc, time::Duration};
use tokio::sync::mpsc;

#[derive(Clone)]
enum Action {
    Start,
    Open,
    Close,
    Request(DeviceId),
    Accept(DeviceId, u32),
    Reject(DeviceId),
    Forget(DeviceId, String),
    Share(DeviceId, String),
    Remove(ShareId, String),
    Browse(DeviceId),
}

impl Action {
    fn busy(&self) -> &'static str {
        match self {
            Self::Start => "Starting discovery…",
            Self::Open => "Opening pairing…",
            Self::Close => "Closing pairing…",
            Self::Request(_) => "Starting pairing…",
            Self::Accept(..) => "Confirming the code…",
            Self::Reject(_) => "Cancelling pairing…",
            Self::Forget(..) => "Forgetting the device…",
            Self::Share(..) => "Sharing the folder…",
            Self::Remove(..) => "Stopping the share…",
            Self::Browse(_) => "Looking up shared folders…",
        }
    }
}

type Sender = mpsc::Sender<Action>;

pub(super) fn show(ui: &Rc<Window>) {
    let dialog = adw::Dialog::builder()
        .title("Devices")
        .content_width(500)
        .content_height(340)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    let body = column();
    body.append(&gtk::Spinner::builder().spinning(true).build());
    view.set_content(Some(&scroll(&body)));
    dialog.set_child(Some(&view));
    dialog.present(Some(&ui.win));

    let ui = ui.clone();
    let (send, mut receive) = mpsc::channel(1);
    glib::spawn_future_local(async move {
        let mut previous = None;
        let mut confirmed = None;
        let mut busy = None;
        while dialog.is_mapped() {
            let result = call(async {
                let status = agent::peer_status(&SOCKET).await?;
                Ok((status, agent::shares(&SOCKET).await?))
            })
            .await;
            if !dialog.is_mapped() {
                break;
            }
            if previous.as_ref() != Some(&result) {
                clear(&body);
                match &result {
                    Ok((status, shares)) => {
                        dialog.set_content_height(
                            if status.device.is_some() || !status.devices.is_empty() {
                                580
                            } else {
                                340
                            },
                        );
                        if status.pending.is_empty() {
                            confirmed = None;
                        }
                        display(&body, &send, status, shares, confirmed, busy);
                    }
                    Err(reason) => body.append(&label(reason)),
                }
                previous = Some(result);
            }
            let Ok(Some(action)) =
                tokio::time::timeout(Duration::from_secs(2), receive.recv()).await
            else {
                continue;
            };
            if !dialog.is_mapped() {
                break;
            }
            let accepted = match &action {
                Action::Accept(id, code) => Some((*id, *code)),
                _ => None,
            };
            busy = Some(action.busy());
            clear(&body);
            match &previous {
                Some(Ok((status, shares))) => {
                    display(&body, &send, status, shares, confirmed, busy);
                }
                Some(Err(reason)) => body.append(&label(reason)),
                None => (),
            }
            body.set_sensitive(false);
            match perform(&ui, &dialog, action).await {
                Ok(()) if accepted.is_some() => confirmed = accepted,
                Err(message) if dialog.is_mapped() => error(&dialog, &message),
                _ => (),
            }
            busy = None;
            previous = None;
            body.set_sensitive(true);
        }
    });
}

fn command(send: &Sender, text: &str, action: Action) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.set_valign(gtk::Align::Center);
    let send = send.clone();
    button.connect_clicked(move |_| {
        let _ = send.try_send(action.clone());
    });
    button
}

fn group(body: &gtk::Box, title: &str) -> adw::PreferencesGroup {
    let section = adw::PreferencesGroup::builder().title(title).build();
    body.append(&section);
    section
}

fn display(
    body: &gtk::Box,
    send: &Sender,
    status: &PeerStatus,
    shares: &ShareList,
    confirmed: Option<(DeviceId, u32)>,
    busy: Option<&str>,
) {
    let about = row(&path(status.name.as_bytes()), "This computer");
    about.add_prefix(&gtk::Image::from_icon_name("computer-symbolic"));
    let here = list();
    here.append(&about);
    body.append(&here);
    if let Some(text) = busy {
        let working = horizontal();
        working.set_halign(gtk::Align::Center);
        working.set_margin_top(8);
        working.set_margin_bottom(8);
        working.append(&gtk::Spinner::builder().spinning(true).build());
        let caption = label(text);
        caption.add_css_class("dim-label");
        working.append(&caption);
        body.append(&working);
    }
    if status.device.is_none() {
        body.append(&label("Discovery announces this computer on your local network. Only paired devices can sync folders you share with them."));
        let start = primary(command(send, "Start discovery", Action::Start));
        start.add_css_class("pill");
        start.set_halign(gtk::Align::Center);
        body.append(&start);
    } else {
        if status.pairing.is_some() {
            about.set_subtitle("Open for pairing");
            about.add_suffix(&command(send, "Close pairing", Action::Close));
        } else {
            about.add_suffix(&command(send, "Allow pairing", Action::Open));
        }
        if let Some(reason) = &status.discovery {
            body.append(&label(reason));
        }
        for request in &status.pending {
            let Ok(id) = request.device.parse() else {
                continue;
            };
            if confirmed == Some((id, request.code)) {
                body.append(&label("Waiting for confirmation on the other device…"));
                continue;
            }
            let section = group(body, "Compare the code on both devices");
            let entry = row(
                &format!("{:03} {:03}", request.code / 1_000, request.code % 1_000),
                &path(request.name.as_bytes()),
            );
            section.add(&entry);
            let answers = horizontal();
            answers.set_halign(gtk::Align::End);
            answers.append(&command(send, "Cancel", Action::Reject(id)));
            answers.append(&primary(command(
                send,
                "Codes match",
                Action::Accept(id, request.code),
            )));
            body.append(&answers);
        }
        if status.pending.is_empty() {
            let nearby = group(body, "Nearby");
            nearby.set_description(Some(
                "Allow pairing on one computer for 10 minutes, then choose Pair on the other.",
            ));
            for peer in status.nearby.iter().filter(|p| !p.paired) {
                let Ok(id) = peer.device.parse() else {
                    continue;
                };
                let entry = row(&path(peer.name.as_bytes()), &peer.address);
                if peer.pairing.is_some() {
                    entry.add_suffix(&command(send, "Pair", Action::Request(id)));
                } else {
                    entry.set_subtitle("Pairing closed");
                }
                nearby.add(&entry);
            }
            if status.nearby.iter().all(|p| p.paired) {
                nearby.add(&row(
                    "Looking for devices…",
                    "Open Foldover on the same network.",
                ));
            }
        }
    }
    for peer in &status.devices {
        let Ok(id) = peer.device.parse() else {
            continue;
        };
        let name = path(peer.name.as_bytes());
        let section = group(body, "Paired device");
        let entry = row(&name, "Paired");
        entry.add_suffix(&command(send, "Forget", Action::Forget(id, name.clone())));
        section.add(&entry);
        for share in shares.shares.iter().filter(|s| s.device == peer.device) {
            let Ok(key) = share.id.parse() else { continue };
            let folder = path(&share.root);
            let entry = row(&path(share.name.as_bytes()), &folder);
            entry.add_suffix(&command(send, "Stop sharing", Action::Remove(key, folder)));
            section.add(&entry);
        }
        let actions = horizontal();
        actions.set_halign(gtk::Align::End);
        actions.append(&command(send, "Share folder…", Action::Share(id, name)));
        actions.append(&command(send, "Browse folders", Action::Browse(id)));
        body.append(&actions);
    }
}

async fn perform(ui: &Rc<Window>, dialog: &adw::Dialog, action: Action) -> Result<(), String> {
    match action {
        Action::Start => {
            call(agent::start_peers(&SOCKET)).await?;
        }
        Action::Open => {
            call(agent::open_pairing(&SOCKET, None)).await?;
        }
        Action::Close => {
            call(agent::close_pairing(&SOCKET)).await?;
        }
        Action::Request(id) => {
            call(agent::pair_device(&SOCKET, id, None)).await?;
        }
        Action::Accept(id, code) => {
            call(agent::confirm_pairing_code(&SOCKET, id, code)).await?;
        }
        Action::Reject(id) => {
            call(agent::cancel_pairing(&SOCKET, id)).await?;
        }
        Action::Forget(id, name) => {
            if confirm(
                dialog,
                "Forget device?",
                &format!("Disconnect {name} and revoke its access to shared folders."),
                "Forget",
                Destructive,
            )
            .await
            {
                call(agent::revoke_device(&SOCKET, id)).await?;
            }
        }
        Action::Remove(id, folder) => {
            if confirm(
                dialog,
                "Stop sharing?",
                &folder,
                "Stop sharing",
                Destructive,
            )
            .await
            {
                call(agent::remove_share(&SOCKET, id)).await?;
            }
        }
        Action::Share(id, name) => {
            let picker = gtk::FileDialog::builder().title("Share folder").build();
            let file = match picker.select_folder_future(Some(&ui.win)).await {
                Ok(file) => file,
                Err(e) if e.matches(gtk::DialogError::Dismissed) => return Ok(()),
                Err(e) => return Err(e.to_string()),
            };
            let folder = file.path().ok_or("Choose a local folder.")?;
            let title = folder
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("Choose a named folder with a UTF-8 name.")?
                .to_owned();
            let root = folder.as_os_str().as_encoded_bytes().to_vec();
            let message = format!(
                "{name} will be able to read, change and delete files in this folder.\n\n{}",
                path(&root)
            );
            if confirm(dialog, "Share folder?", &message, "Share", Suggested).await {
                call(async move { agent::add_share(&SOCKET, id, &root, &title).await }).await?;
            }
        }
        Action::Browse(id) => {
            let folders = call(agent::peer_shares(&SOCKET, id)).await?;
            if !dialog.is_mapped() {
                return Ok(());
            }
            let choices = adw::AlertDialog::new(
                Some("Shared folders"),
                Some(if folders.shares.is_empty() {
                    "Share a folder from the other device first."
                } else {
                    "Choose a folder to use in a new pair."
                }),
            );
            choices.add_response("cancel", "Cancel");
            choices.set_close_response("cancel");
            let names = gtk::StringList::new(&[]);
            for share in &folders.shares {
                names.append(&path(share.name.as_bytes()));
            }
            let picker = gtk::DropDown::new(Some(names), gtk::Expression::NONE);
            if !folders.shares.is_empty() {
                picker.set_enable_search(true);
                choices.set_extra_child(Some(&picker));
                choices.add_response("use", "New pair");
                choices.set_response_appearance("use", Suggested);
            }
            if choices.choose_future(Some(dialog)).await == "use" {
                let share = folders
                    .shares
                    .get(picker.selected() as usize)
                    .ok_or("Select a shared folder.")?;
                let key: ShareId = share.id.parse().map_err(|_| "Invalid shared folder ID.")?;
                dialog.close();
                editor::from_device(ui, &share.name, &format!("peer://{id}/{key}"));
            }
        }
    }
    Ok(())
}
