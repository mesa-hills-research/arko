//! A device that opened a link to the page and waits for the user to let it
//! in, which a device already in can answer, in a card above the message
//! box, apart from the approval tray. Its buttons take no tap until the
//! request has shown long enough to read.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::{page, post};
use crate::protocol::{ALLOW_DEVICE, DENY_DEVICE, DEVICE_ALLOWS, ShownApprovals};

/// The first device that waits, with Deny and Allow.
#[component]
pub fn Devices() -> impl IntoView {
    let page = page();
    let devices = Memo::new(move |_| page.status.with(|status| status.devices.clone()));
    let first = Memo::new(move |_| devices.with(|devices| devices.first().cloned()));
    // The request shown and whether it has shown long enough to answer.
    let ready = RwSignal::new(None::<u64>);
    let sending = RwSignal::new(false);
    Effect::new(move |_| {
        let Some(id) = first.with(|first| first.as_ref().map(|request| request.id)) else {
            // (A request that comes later, with this one's number, waits too.)
            ready.set(None);
            return;
        };
        if ready.get_untracked() == Some(id) {
            return;
        }
        ready.set(None);
        leptos::leptos_dom::helpers::set_timeout(
            move || {
                if first.with_untracked(|first| first.as_ref().map(|request| request.id))
                    == Some(id)
                {
                    ready.try_set(Some(id));
                }
            },
            std::time::Duration::from_millis(ShownApprovals::READ_MS),
        );
    });
    let answer = move |allow: bool| {
        let Some(id) = ready.get_untracked() else {
            return;
        };
        sending.set(true);
        spawn_local(async move {
            post(
                "/api/devices",
                serde_json::json!({ "id": id, "allow": allow }),
            )
            .await;
            sending.set(false);
        });
    };
    let disabled = move || sending.get() || ready.get().is_none();
    view! {
        {move || first.get().map(|request| view! {
            <section class="tray device" aria-label=request.asks()>
                <p class="device-asks">{request.asks()}</p>
                <p class="device-allows">{DEVICE_ALLOWS}</p>
                {move || {
                    let count = devices.with(Vec::len);
                    (count > 1).then(|| view! { <p class="device-allows">{format!("1 of {count}")}</p> })
                }}
                <div class="tray-foot">
                    <button type="button" class="btn outline small" disabled=disabled
                        on:click=move |_| answer(false)>{DENY_DEVICE}</button>
                    <button type="button" class="btn primary small" disabled=disabled
                        on:click=move |_| answer(true)>{ALLOW_DEVICE}</button>
                </div>
            </section>
        })}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::DeviceRequest;

    /// The card asks in the words every front end uses, counts the others
    /// waiting, and its buttons take no tap at first.
    #[test]
    fn the_card_names_the_device_and_waits_to_be_read() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            assert!(!view! { <Devices /> }.to_html().contains("<section"));
            page.status.update(|status| {
                status.devices = vec![
                    DeviceRequest {
                        id: 1,
                        device: "Safari on iPhone".into(),
                        from: "192.168.1.23".into(),
                    },
                    DeviceRequest {
                        id: 2,
                        device: "curl".into(),
                        from: "this computer".into(),
                    },
                ]
            });
            let html = view! { <Devices /> }.to_html();
            for words in [
                "Safari on iPhone (192.168.1.23) asks to open the web page",
                DEVICE_ALLOWS,
                "1 of 2",
                ">Deny</button>",
                ">Allow</button>",
            ] {
                assert!(html.contains(words), "{words}: {html}");
            }
            assert_eq!(html.matches("disabled").count(), 2, "{html}");
        });
    }
}
