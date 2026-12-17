//! Native dashboard: a depot desk built from small, testable modules.

pub mod art;
pub mod backdrop;
pub mod collection;
pub mod covers;
pub mod discover;
pub mod inspector;
pub mod model;
pub mod settings;
pub mod shell;
pub mod system;
pub mod theme;
pub mod worker;

pub use shell::run;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    #[test]
    #[ignore = "requires a GTK display"]
    fn dashboard_icons_resolve_without_placeholders() {
        adw::init().unwrap();
        let display = gtk::gdk::Display::default().unwrap();
        let theme = gtk::IconTheme::for_display(&display);
        let mut names = BTreeSet::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(path).unwrap();
            names.extend(
                source
                    .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != '-')
                    .filter(|name| name.ends_with("-symbolic") && !name.starts_with('-'))
                    .map(str::to_owned),
            );
        }
        assert!(!names.is_empty());
        let missing: Vec<_> = names
            .iter()
            .filter(|name| {
                let icon = theme.lookup_icon(
                    name,
                    &[],
                    24,
                    1,
                    gtk::TextDirection::Ltr,
                    gtk::IconLookupFlags::empty(),
                );
                icon.icon_name()
                    .is_none_or(|resolved| resolved == Path::new("image-missing"))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "unresolved dashboard icons: {missing:?}"
        );
    }
}
