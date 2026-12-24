//! The GPU process's life (M41 step 1, D38): over its channel with the
//! browser (its standard input and output, or pipes in memory for a
//! thread), the hello first, then each client's batches handed to the
//! [`GpuService`] and its replies sent back. A batch the service refuses,
//! or one that panics in it, ends that client alone.

use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;

use super::service::GpuService;
use super::wire::{self, FromGpu, GPU_VERSION, ToGpu};
use crate::ipc::{self, Bytes, Sender};

/// Runs the GPU service over `input` and `output` until the browser
/// goes; Err for a browser that breaks the protocol.
pub fn run(
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<(), String> {
    let sender: Sender<FromGpu> = Sender::new(output);
    let (to_loop, inputs) = mpsc::channel::<Option<ToGpu>>();
    let closing = to_loop.clone();
    ipc::spawn_reader::<ToGpu, _>(
        "gpu-reader",
        input,
        move |message| {
            let _ = to_loop.send(Some(message));
        },
        move |_| {
            let _ = closing.send(None);
        },
    )
    .map_err(|error| format!("no reader thread: {error}"))?;
    let fallback_only = match inputs.recv() {
        Ok(Some(ToGpu::Hello {
            version,
            fallback_only,
        })) if version == GPU_VERSION => fallback_only,
        Ok(Some(ToGpu::Hello { version, .. })) => {
            return Err(format!("a hello of version {version}, not {GPU_VERSION}"));
        }
        Ok(Some(message)) => return Err(format!("{message:?} before the hello")),
        Ok(None) | Err(_) => return Ok(()),
    };
    sender
        .send(&FromGpu::Hello {
            version: GPU_VERSION,
        })
        .map_err(|_| "the browser is gone".to_owned())?;
    let mut service = GpuService::new(fallback_only);
    // The machine's adapter looked for at once, off this loop: a page's
    // first context does not wait for it (the lead's ruling (a2)).
    service.warm();
    while let Ok(Some(message)) = inputs.recv() {
        let mut answers = Vec::new();
        let mut handled = None;
        match message {
            ToGpu::Client { client, bytes } => {
                handled = Some(client);
                let handled = catch_unwind(AssertUnwindSafe(|| service.handle(client, &bytes.0)));
                match handled {
                    Ok(Ok(replies)) => answers.extend(batches(client, replies)),
                    Ok(Err(why)) => {
                        service.gone(client);
                        answers.push(FromGpu::Bad { client, why });
                    }
                    Err(_) => {
                        service.gone(client);
                        answers.push(FromGpu::Bad {
                            client,
                            why: "its request panicked the GPU service".to_owned(),
                        });
                    }
                }
                // Handled: the browser's watch hears so (G256).
                answers.push(FromGpu::Done { client });
            }
            ToGpu::Gone { client } => service.gone(client),
            ToGpu::Hello { .. } => return Err("a second hello".to_owned()),
        }
        // What the devices told meanwhile, each to its client; a device
        // lost to a driver reset, the client whose batch found it.
        let events = service.events();
        answers.extend(reset(handled, &events));
        for (client, event) in events {
            answers.extend(batches(client, vec![event]));
        }
        for answer in answers {
            if sender.send(&answer).is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// What tells the browser of a device lost to a driver reset (G256
/// step 2): a device lost and not destroyed among `events`, found while
/// client `handled`'s batch was handled. A reset loses every device on
/// the adapter; the client whose work found it is the one blamed, as
/// the page that keeps the GPU busy is the one whose work finds it.
fn reset(handled: Option<u32>, events: &[(u32, wire::Reply)]) -> Option<FromGpu> {
    let client = handled?;
    events.iter().find_map(|(_, event)| match event {
        wire::Reply::DeviceLost {
            destroyed: false,
            message,
            ..
        } => Some(FromGpu::Reset {
            client,
            why: message.clone(),
        }),
        _ => None,
    })
}

/// `replies` for `client`, in messages of bounded size.
fn batches(client: u32, replies: Vec<wire::Reply>) -> impl Iterator<Item = FromGpu> {
    wire::reply_batches(replies)
        .into_iter()
        .map(move |bytes| FromGpu::Client {
            client,
            bytes: Bytes(bytes),
        })
}

#[cfg(test)]
mod reset_tests {
    use super::*;

    #[test]
    fn a_device_lost_to_a_reset_blames_the_client_whose_batch_found_it() {
        let lost = |device, destroyed| wire::Reply::DeviceLost {
            device,
            destroyed,
            message: "removed".to_owned(),
        };
        // Every client's device lost; the one being handled blamed.
        let events = [(4, lost(1, false)), (9, lost(2, false))];
        assert!(matches!(
            reset(Some(9), &events),
            Some(FromGpu::Reset { client: 9, why }) if why == "removed"
        ));
        // Destroyed by its page: no reset.
        assert!(reset(Some(4), &[(4, lost(1, true))]).is_none());
        // Found with no client's batch handled: no one blamed.
        assert!(reset(None, &events).is_none());
    }
}
