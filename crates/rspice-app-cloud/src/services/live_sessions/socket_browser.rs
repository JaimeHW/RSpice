//! The connection of a live session in the browser.

use std::time::Duration;

use rspice_cloud_client::contract::LIVE_SESSION_PROTOCOL;
use tokio::sync::mpsc;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use web_sys::{CloseEvent, Event, MessageEvent, WebSocket};

/// What the browser may hold of what it was given to send. It says nothing
/// when it has room again, so it is asked every few milliseconds.
const HELD_BY_BROWSER: u32 = 1024 * 1024;
const ASK_AGAIN: Duration = Duration::from_millis(10);

pub(super) enum Incoming {
    Message(Vec<u8>),
    Closed { code: Option<u16>, reason: String },
}

enum Heard {
    Open,
    Incoming(Incoming),
}

/// The browser's socket and what it calls. Both go together, and the socket
/// is closed with them.
struct Socket {
    socket: WebSocket,
    _calls: (
        Closure<dyn FnMut(Event)>,
        Closure<dyn FnMut(MessageEvent)>,
        Closure<dyn FnMut(CloseEvent)>,
    ),
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        let _ = self.socket.close();
    }
}

pub(super) struct Writer(WebSocket);
pub(super) struct Reader {
    socket: Socket,
    heard: mpsc::UnboundedReceiver<Heard>,
}

pub(super) async fn sleep(time: Duration) {
    let milliseconds = u32::try_from(time.as_millis()).unwrap_or(i32::MAX as u32);
    gloo_timers::future::TimeoutFuture::new(milliseconds).await;
}

pub(super) async fn connect(
    api_origin: &str,
    endpoint: &str,
    ticket: &str,
) -> Option<(Writer, Reader)> {
    let address = api_origin.replacen("http", "ws", 1) + endpoint;
    let protocols = js_sys::Array::of2(&LIVE_SESSION_PROTOCOL.into(), &ticket.into());
    let socket = WebSocket::new_with_str_sequence(&address, &protocols.into()).ok()?;
    socket.set_binary_type(web_sys::BinaryType::Arraybuffer);

    let (tell, heard) = mpsc::unbounded_channel();
    let opened = tell.clone();
    let on_open = Closure::wrap(Box::new(move |_: Event| {
        let _ = opened.send(Heard::Open);
    }) as Box<dyn FnMut(_)>);
    socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    let arrived = tell.clone();
    let on_message = Closure::wrap(Box::new(move |event: MessageEvent| {
        if let Ok(message) = event.data().dyn_into::<js_sys::ArrayBuffer>() {
            let message = js_sys::Uint8Array::new(&message).to_vec();
            let _ = arrived.send(Heard::Incoming(Incoming::Message(message)));
        }
    }) as Box<dyn FnMut(_)>);
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    let on_close = Closure::wrap(Box::new(move |event: CloseEvent| {
        let _ = tell.send(Heard::Incoming(Incoming::Closed {
            code: Some(event.code()),
            reason: event.reason(),
        }));
    }) as Box<dyn FnMut(_)>);
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));

    let mut reader = Reader {
        socket: Socket {
            socket: socket.clone(),
            _calls: (on_open, on_message, on_close),
        },
        heard,
    };
    match reader.heard.recv().await {
        Some(Heard::Open) if socket.protocol() == LIVE_SESSION_PROTOCOL => {
            Some((Writer(socket), reader))
        }
        _ => None,
    }
}

impl Writer {
    /// Whether the connection took the message.
    pub(super) async fn send(&mut self, message: Vec<u8>) -> bool {
        while self.0.buffered_amount() > HELD_BY_BROWSER {
            if self.0.ready_state() != WebSocket::OPEN {
                return false;
            }
            sleep(ASK_AGAIN).await;
        }
        self.0.ready_state() == WebSocket::OPEN && self.0.send_with_u8_array(&message).is_ok()
    }
}

impl Reader {
    pub(super) async fn next(&mut self) -> Incoming {
        loop {
            match self.heard.recv().await {
                Some(Heard::Incoming(incoming)) => return incoming,
                Some(Heard::Open) => {}
                None => {
                    return Incoming::Closed {
                        code: None,
                        reason: String::new(),
                    };
                }
            }
        }
    }
}

/// Close the connection with `code` and wait until the server has heard it.
pub(super) async fn close(_writer: Writer, mut reader: Reader, code: u16) {
    if reader.socket.socket.close_with_code(code).is_ok() {
        while let Incoming::Message(_) = reader.next().await {}
    }
}
