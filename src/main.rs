//! Entry point. The app's name and ids live in `brand.rs`, its look in `theme.rs`.
//!
//!   app.exe                 open the app
//!   app.exe --auto-update   internal: background update check/download
//!   app.exe --shots <dir>   write screenshots of made-up scenes, then exit
//!                           (add --theme dark for the dark look)

#![windows_subsystem = "windows"]

mod app;
mod feedback;
mod autostart;
mod brand;
mod diag;
mod history;
mod i18n;
mod live;
mod monitor;
mod overlay;
mod pause;
mod settings;
mod startup;
mod win;
mod shots;
mod theme;
mod tray;
mod update;

fn main() {
    // First thing, always: Velopack may need to run an install/uninstall/
    // update hook and exit before any of our own argument handling runs.
    update::run_app_hooks();

    let args: Vec<String> = std::env::args().skip(1).collect();

    // The detached child spawned below; must not spawn another.
    if args.first().map(String::as_str) == Some("--auto-update") {
        update::run_background_update();
        return;
    }
    if !args.iter().any(|a| a == "--shots") {
        update::maybe_spawn_background_update();
    }

    // A renamed app finds its sign-in entry under the old name.
    if !args.iter().any(|a| a == "--shots") {
        autostart::adopt_old_names();
    }

    // A pause that a quit or crash cut short must not leave apps frozen.
    // While a collector runs, its pause is its own business.
    if !args.iter().any(|a| a == "--shots") && !win::mutex_exists(brand::COLLECTOR_MUTEX) {
        pause::release_all();
    }

    // The window, the overlay and the tray icon each run in their own process:
    // every one picks the language here. `--lang <locale>` is for checking
    // layouts (screenshots) without changing Windows' language.
    let forced = args.windows(2).find(|a| a[0] == "--lang").map(|a| i18n::Lang::from_locale(&a[1]));
    i18n::set_current(forced.or(settings::load().language).unwrap_or_else(i18n::Lang::system));

    if let Err(e) = app::run(args) {
        eprintln!("{e}");
    }
}
