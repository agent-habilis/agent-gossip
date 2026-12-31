/// Give the page a turn: it runs what waits, paint included, before this resolves.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn next_macrotask() {
    let mut ports = None;
    let posted = js_sys::Promise::new(&mut |resolve, _reject| {
        // A tab without the API would only lose the paint between 2 batches, so it goes on at once.
        let Ok(channel) = web_sys::MessageChannel::new() else {
            let _ = resolve.call0(&resolve);
            return;
        };
        channel.port1().set_onmessage(Some(&resolve));
        if channel
            .port2()
            .post_message(&js_sys::Boolean::from(true))
            .is_err()
        {
            let _ = resolve.call0(&resolve);
        }
        ports = Some(channel);
    });
    let _ = wasm_bindgen_futures::JsFuture::from(posted).await;
    // An open port with a listener is never collected.
    if let Some(channel) = ports {
        channel.port1().close();
        channel.port2().close();
    }
}

/// The lib without `host` also builds off the browser, to be linted.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn next_macrotask() {
    n0_future::time::sleep(std::time::Duration::ZERO).await;
}
