#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mellow::init_channels;
    use mellow::library::{Library, LibraryConfig, LibraryRequest};
    use mellow::ui::UpdateUI;

    #[test]
    fn library_directories_config() {
        // NOTE: This test relies on specific order of channel messages
        // (I don't know how else to test undo functionallity)

        let dirs_1 = vec![PathBuf::from("/some/dir"), PathBuf::from("/test")];
        let (_, library_rx, ui_rx, _) = init_channels().unwrap();
        let mut library = Library::init(LibraryConfig::new(dirs_1.clone()), library_rx);
        if let UpdateUI::SetLibraryDirs(ui_dirs) = ui_rx.recv_blocking().unwrap() {
            assert_eq!(ui_dirs, dirs_1, "UI directories differ from `dirs_1`");
        } else {
            panic!("First response was not `SetLibraryDirs`");
        }

        let dirs_2 = vec![PathBuf::from("/test"), PathBuf::from("/testing")];
        library.set_directories(dirs_2.clone());
        assert_eq!(
            *library.config.directories(),
            dirs_2,
            "Directories differ from `dirs_2`"
        );

        if let UpdateUI::SetLibraryDirs(ui_dirs) = ui_rx.recv_blocking().unwrap() {
            assert_eq!(ui_dirs, dirs_2, "UI directories differ from `dirs_2`");
        } else {
            panic!("Response was not `SetLibraryDirs`");
        }

        if let UpdateUI::Notification(_, Some(undo)) = ui_rx.recv_blocking().unwrap() {
            (undo.action)();
            match library.rx.recv().unwrap() {
                LibraryRequest::RunLibraryTask(undo) => undo(&mut library),
                _ => panic!("Expected `RunLibraryTask` from the undo action"),
            }
            assert_eq!(
                *library.config.directories(),
                dirs_1,
                "Undo did not revert directories to `dirs_1`"
            );
        } else {
            panic!("Response was not `Notification`");
        }

        // NOTE: It may also be worth testing for the following behavior:
        // - that directories are always sorted
        // - that duplicate entries are rejected (currently handled by the UI)
        // - that empty entries are rejected (currently relies on the file picker)
    }
}
