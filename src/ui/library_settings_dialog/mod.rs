use adw::subclass::prelude::*;
use glib::Object;
use gtk::glib;

mod imp;

glib::wrapper! {
    pub struct LibrarySettingsDialog(ObjectSubclass<imp::LibrarySettingsDialog>)
        @extends adw::PreferencesDialog, adw::Dialog, gtk::Widget,
        @implements
            gtk::Accessible, gtk::Actionable, gtk::Buildable, gtk::Orientable, gtk::ConstraintTarget;
}

impl LibrarySettingsDialog {
    #[must_use]
    pub fn with_directories(directories: &[String]) -> Self {
        let dialog: Self = Object::builder().build();
        dialog.imp().set_directories(directories);
        dialog
    }
}
