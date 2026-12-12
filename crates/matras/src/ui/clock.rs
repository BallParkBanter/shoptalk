//! Time-of-day display, following the desktop's 12h/24h setting.
//!
//! GNOME stores the choice as `org.gnome.desktop.interface` `clock-format`
//! ("12h" or "24h"); Bo's phone is set to "12h", so times read "3:07 PM" rather than "15:07". Where the schema is absent (no desktop
//! session, bare test runs) the fallback is 12h.

use gtk::glib;

/// The moment as the user's clock shows it: "3:07 PM" for 12h, "15:07" for 24h.
pub fn time_text(dt: &glib::DateTime) -> String {
    if is_12h() {
        twelve_hour(dt)
    } else {
        twenty_four_hour(dt)
    }
}

fn is_12h() -> bool {
    thread_local! {
        static TWELVE: std::cell::OnceCell<bool> = const { std::cell::OnceCell::new() };
    }
    // Asked once per run: every message row shows a time.
    TWELVE.with(|c| *c.get_or_init(read_12h))
}

/// Shoptalk runs as a Flatpak: inside the sandbox GSettings has its own copy of the
/// schema and reads its default ("24h"), not the phone's choice (shoptalk #35, checked on
/// the phone: sandbox '24h', phone '12h'). The settings portal reports the real value, so
/// ask it first; GSettings is only the fallback outside a sandbox, and 12h the last resort.
fn read_12h() -> bool {
    if let Some(v) = portal_clock_format() {
        return v == "12h";
    }
    let Some(source) = gtk::gio::SettingsSchemaSource::default() else {
        return true;
    };
    if source.lookup("org.gnome.desktop.interface", false).is_none() {
        return true;
    }
    let settings = gtk::gio::Settings::new("org.gnome.desktop.interface");
    gtk::gio::prelude::SettingsExt::string(&settings, "clock-format").as_str() == "12h"
}

fn portal_clock_format() -> Option<String> {
    use gtk::gio::prelude::*;
    let bus = gtk::gio::bus_get_sync(gtk::gio::BusType::Session, gtk::gio::Cancellable::NONE).ok()?;
    let reply = bus
        .call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "ReadOne",
            Some(&("org.gnome.desktop.interface", "clock-format").to_variant()),
            None,
            gtk::gio::DBusCallFlags::NONE,
            500,
            gtk::gio::Cancellable::NONE,
        )
        .ok()?;
    // (v) holding a string
    let inner = reply.child_value(0).as_variant()?;
    inner.str().map(str::to_string)
}

fn twelve_hour(dt: &glib::DateTime) -> String {
    // %l is the 12h hour without a leading zero; the space before %p is what
    // distinguishes " 3:07 PM" from "13:07 PM", and we trim it back.
    dt.format("%l:%M %p")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn twenty_four_hour(dt: &glib::DateTime) -> String {
    dt.format("%H:%M")
        .map(|s| s.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_settings_format_the_same_moment() {
        let local = glib::TimeZone::local();
        let dt = glib::DateTime::new(&local, 2026, 12, 12, 15, 7, 0.0).unwrap();
        assert_eq!(twelve_hour(&dt), "3:07 PM");
        assert_eq!(twenty_four_hour(&dt), "15:07");
        let midnight = glib::DateTime::new(&local, 2026, 12, 12, 0, 5, 0.0).unwrap();
        assert_eq!(twelve_hour(&midnight), "12:05 AM");
        assert_eq!(twenty_four_hour(&midnight), "00:05");
    }
}
