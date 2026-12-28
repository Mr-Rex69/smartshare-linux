use std::process::Command;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation, ScrolledWindow, Switch};
use libadwaita as adw;
use libadwaita::prelude::*;

const APP_ID: &str = "org.smartshare.Desktop";

fn cli_call(args: &[&str]) -> String {
    Command::new("smartshare-cli")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|e| format!("Daemon unavailable ({e}). Start smartshared first."))
}

fn main() {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_ui);
    app.run();
}

fn build_ui(app: &adw::Application) {
    let status_label = Label::builder()
        .label(cli_call(&["status"]))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["monospace"])
        .build();

    let status_group = adw::PreferencesGroup::builder()
        .title("This Device")
        .description("Local SmartShare daemon status (org.smartshare.Daemon1)")
        .build();
    status_group.add(&status_label);

    let pair_switch = Switch::builder().valign(gtk4::Align::Center).build();
    let pair_row = adw::ActionRow::builder()
        .title("Accept Incoming Pairing")
        .subtitle("Allow your Android phone to pair via QR code or mDNS")
        .build();
    pair_row.add_suffix(&pair_switch);
    pair_switch.connect_state_set(|_, active| {
        cli_call(&["pair-mode", if active { "on" } else { "off" }]);
        gtk4::glib::Propagation::Proceed
    });

    let pairing_group = adw::PreferencesGroup::builder().title("Pairing").build();
    pairing_group.add(&pair_row);

    let devices_label = Label::builder()
        .label(cli_call(&["devices"]))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["monospace"])
        .build();
    let discover_label = Label::builder()
        .label(cli_call(&["discover"]))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["monospace"])
        .build();

    let refresh_btn = Button::with_label("Refresh");
    let status_c = status_label.clone();
    let devices_c = devices_label.clone();
    let discover_c = discover_label.clone();
    refresh_btn.connect_clicked(move |_| {
        status_c.set_label(&cli_call(&["status"]));
        devices_c.set_label(&cli_call(&["devices"]));
        discover_c.set_label(&cli_call(&["discover"]));
    });

    let devices_group = adw::PreferencesGroup::builder()
        .title("Paired Devices")
        .header_suffix(&refresh_btn)
        .build();
    devices_group.add(&devices_label);

    let nearby_group = adw::PreferencesGroup::builder()
        .title("Nearby (mDNS LAN)")
        .build();
    nearby_group.add(&discover_label);

    let content = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(18)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    content.append(&status_group);
    content.append(&pairing_group);
    content.append(&devices_group);
    content.append(&nearby_group);

    let scroller = ScrolledWindow::builder().child(&content).build();
    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroller));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("SmartShare")
        .default_width(560)
        .default_height(520)
        .content(&toolbar)
        .build();
    window.present();
}
