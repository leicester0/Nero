//! Held actual native system webview, not an HTML mock or fallback browser.
//! Separate preview binary; no real profile selection/import. No script or
//! native message bridge, credentials, automatic network/provider call, or
//! external navigation. This source is not compiled or Mac-tested yet.
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Shared UI preview currently requires macOS system WebKit.");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(message)=run(){
        // Generic fixed errors only: no URL, cookie, provider, profile path
        // or WebView framework debug output.
        eprintln!("{message}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
fn run()->Result<(),&'static str>{
    use nero_server::shared_shell_preview::SharedShellPreview;
    use tao::{event::{Event,WindowEvent},event_loop::{ControlFlow,EventLoop},window::WindowBuilder};
    use wry::{WebViewBuilder,NewWindowResponse,PermissionResponse};

    // Explicit synthetic local model and port, no default to user's
    // configured personalized account/remote provider or active profile.
    // The app starts a fresh owner-only synthetic profile and does not
    // call the provider during setup.
    let mut args=std::env::args().skip(1);
    if args.next().as_deref()!=Some("--isolated-local-model"){return Err("Use --isolated-local-model MODEL PORT for the isolated preview.");}
    let model=args.next().ok_or("Supply an explicit preview model tag.")?;
    let port=args.next().and_then(|p|p.parse::<u16>().ok()).filter(|port|*port>0).ok_or("Supply an explicit preview loopback port.")?;
    if args.next().is_some(){return Err("Unexpected preview arguments.");}

    let mut owner=SharedShellPreview::fresh(&model,port).map_err(|_|"Could not safely start the isolated preview owner.")?;
    let navigation=owner.navigation();
    let (url,headers)=owner.take_bootstrap().ok_or("Preview owner bootstrap unavailable.")?;
    let event_loop=EventLoop::new();
    let window=WindowBuilder::new().with_title("Nero Shared UI Preview")
        .with_inner_size(tao::dpi::LogicalSize::new(1360.,900.))
        .with_min_inner_size(tao::dpi::LogicalSize::new(420.,500.))
        .build(&event_loop).map_err(|_|"Could not create the preview window.")?;
    // Wry 0.58.1 uses an actual WKWebView under macOS. Incognito maps to
    // WKWebsiteDataStore::nonPersistentDataStore; existing Safari data is
    // not used. Use original native HTTP origin, never wry:// or file://.
    let webview=WebViewBuilder::new()
        .with_incognito(true)
        .with_javascript_disabled()
        .with_devtools(false)
        .with_general_autofill_enabled(false)
        .with_back_forward_navigation_gestures(false)
        .with_navigation_handler(move |url|navigation.allows(&url))
        .with_new_window_req_handler(|_,_|NewWindowResponse::Deny)
        .with_permission_handler(|_|PermissionResponse::Deny)
        .with_download_started_handler(|_,_|false)
        .with_drag_drop_handler(|_|true)
        .with_url_and_headers(url,headers)
        .build(&window).map_err(|_|"Could not initialize the isolated system WebView.")?;

    event_loop.run(move |event,_,flow|{
        *flow=ControlFlow::Wait;
        // Keep the actual WebView and owner service alive together.
        let _view=&webview;
        if let Event::WindowEvent{event:WindowEvent::CloseRequested,..}=event{
            if owner.try_close(){*flow=ControlFlow::Exit;}
            else{
                // Do not terminate or silently discard active work or an
                // unacknowledged typed write outcome; finish/cancel/ack in
                // the actual page and retry normal window close.
                window.set_title("Nero Shared UI Preview — finish or acknowledge pending work before closing");
            }
        }
    });
}
