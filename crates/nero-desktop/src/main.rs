fn main() -> eframe::Result<()> {
    let store = nero_desktop::Store::new(nero_config::nero_home());
    let app = nero_desktop::Desktop::from_store(store);
    eframe::run_native(
        "Nero",
        eframe::NativeOptions {
            viewport: eframe::egui::ViewportBuilder::default()
                .with_inner_size([1360.0, 900.0])
                .with_min_inner_size([420.0, 500.0]),
            ..Default::default()
        },
        Box::new(move |_cc| Ok(Box::new(app))),
    )
}
