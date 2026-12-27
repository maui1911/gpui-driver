//! Keys and mouse buttons that stay down between requests.
//!
//! Every CLI call is a connection of its own, so a closed connection cannot mean "let go".
//! Each press has a time limit instead: when that passes, the app releases the input itself.
//! Nothing is pressed outside the app, so an app that ends leaves nothing down.

use std::cell::{Cell, RefCell, RefMut};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, AsyncApp, MouseButton, PlatformInput};
use gpui_driver_protocol::{ErrorKind, LONGEST_DOWN_MS};

type Failure = (ErrorKind, String);

/// There is one keyboard and one mouse, whatever the number of windows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Input {
    /// The name of the key, without modifiers.
    Key(String),
    Button(MouseButton),
}

impl std::fmt::Display for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Input::Key(key) => write!(f, "key {key:?}"),
            Input::Button(button) => write!(f, "{button:?} mouse button"),
        }
    }
}

struct Press {
    number: u64,
    input: Input,
    window: AnyWindowHandle,
    /// Sent to the window when the input goes up.
    release: PlatformInput,
    since: Instant,
}

impl Press {
    fn let_go(self, cx: &mut AsyncApp) -> Result<Duration, Failure> {
        let held = cx.background_executor().now() - self.since;
        self.window
            .update(cx, |_, window, cx| window.dispatch_event(self.release, cx))
            .map_err(|e| (ErrorKind::Internal, e.to_string()))?;
        Ok(held)
    }
}

/// Everything that is down now.
#[derive(Clone, Default)]
pub(crate) struct Held {
    presses: Rc<RefCell<Vec<Press>>>,
    count: Rc<Cell<u64>>,
}

impl Held {
    /// The presses in windows that still exist.
    fn presses(&self, cx: &mut AsyncApp) -> RefMut<'_, Vec<Press>> {
        let windows = cx.update(|cx| cx.windows());
        let mut presses = self.presses.borrow_mut();
        presses.retain(|press| {
            windows
                .iter()
                .any(|window| window.window_id() == press.window.window_id())
        });
        presses
    }

    /// Fails when `input` is down: nobody can press it a second time.
    pub fn check_up(&self, cx: &mut AsyncApp, input: &Input) -> Result<(), Failure> {
        if self.presses(cx).iter().any(|press| press.input == *input) {
            return Err((
                ErrorKind::Internal,
                format!("{input} is already down, release it first"),
            ));
        }
        Ok(())
    }

    /// The mouse button to report while the pointer moves.
    pub fn button(&self, cx: &mut AsyncApp) -> Option<MouseButton> {
        self.presses(cx).iter().find_map(|press| match press.input {
            Input::Button(button) => Some(button),
            Input::Key(_) => None,
        })
    }

    /// Remembers that `input` went down, and releases it after `limit` if nobody else did.
    /// Returns the number of this press.
    pub fn add(
        &self,
        cx: &mut AsyncApp,
        window: AnyWindowHandle,
        input: Input,
        release: PlatformInput,
        limit: Duration,
    ) -> u64 {
        let number = self.count.get() + 1;
        self.count.set(number);
        self.presses.borrow_mut().push(Press {
            number,
            input,
            window,
            release,
            since: cx.background_executor().now(),
        });

        let held = self.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(limit).await;
            if let Some(press) = held.take(cx, |press| press.number == number) {
                log::warn!(
                    "gpui-driver: released {} after its limit of {limit:?}",
                    press.input
                );
                let _ = press.let_go(cx);
            }
        })
        .detach();
        number
    }

    /// Releases `input` in the window where it went down. Returns how long it was down.
    /// With `number`, only that press: the end of a hold must not end a later press.
    pub fn release(
        &self,
        cx: &mut AsyncApp,
        input: &Input,
        number: Option<u64>,
    ) -> Result<Duration, Failure> {
        let is_later = |press: &Press| {
            press.input == *input && number.is_some_and(|number| press.number != number)
        };
        if self.presses(cx).iter().any(is_later) {
            return Err((
                ErrorKind::Internal,
                format!("{input} was released before, and is now down by another press"),
            ));
        }
        let press = self.take(cx, |press| press.input == *input).ok_or_else(|| {
            (
                ErrorKind::Internal,
                format!(
                    "{input} is not down: never pressed, already released after its time limit, \
                     or its window closed"
                ),
            )
        })?;
        press.let_go(cx)
    }

    fn take(&self, cx: &mut AsyncApp, is_it: impl Fn(&Press) -> bool) -> Option<Press> {
        let mut presses = self.presses(cx);
        let index = presses.iter().position(is_it)?;
        Some(presses.remove(index))
    }
}

pub(crate) fn time_limit(max_ms: u64) -> Result<Duration, Failure> {
    if !(1..=LONGEST_DOWN_MS).contains(&max_ms) {
        return Err((
            ErrorKind::Internal,
            format!("max_ms must be between 1 and {LONGEST_DOWN_MS}, not {max_ms}"),
        ));
    }
    Ok(Duration::from_millis(max_ms))
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;

    use futures::channel::{mpsc, oneshot};
    use gpui::{
        Context, Entity, FocusHandle, KeyDownEvent, KeyUpEvent, MouseButton, MouseMoveEvent,
        TestAppContext, Window, WindowHandle, div, prelude::*, px,
    };
    use gpui_driver_protocol::{ErrorKind, RpcRequest, RpcResponse};
    use serde_json::{Value, json};

    use crate::DriverExt;
    use crate::handlers::{self, DriverMeta};
    use crate::server::Job;

    /// The element registry is shared by the whole process and every test app numbers its
    /// windows from the start, so only one test may use it at a time.
    static REGISTRY: Mutex<()> = Mutex::new(());

    /// Writes down which input reached the app.
    struct Pad {
        focus: FocusHandle,
        talk_focus: FocusHandle,
        seen: Vec<String>,
    }

    impl Pad {
        fn saw(&mut self, what: impl Into<String>, cx: &mut Context<Self>) {
            self.seen.push(what.into());
            cx.notify();
        }
    }

    impl Render for Pad {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    this.saw(format!("{} down", event.keystroke.key), cx);
                    if event.keystroke.key == "escape" {
                        window.remove_window();
                    }
                }))
                .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                    this.saw(format!("{} up", event.keystroke.key), cx);
                }))
                .child(
                    div()
                        .id("talk")
                        .track_focus(&self.talk_focus)
                        .w(px(100.))
                        .h(px(40.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.saw("button down", cx)),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.saw("button up", cx)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.saw("click", cx)))
                        .driver_id("talk"),
                )
                .child(
                    div()
                        .id("other")
                        .w(px(100.))
                        .h(px(40.))
                        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                            this.saw(format!("move with {:?}", event.pressed_button), cx);
                        }))
                        .driver_id("other"),
                )
        }
    }

    struct Bench {
        cx: TestAppContext,
        window: WindowHandle<Pad>,
        jobs: mpsc::UnboundedSender<Job>,
        _alone: MutexGuard<'static, ()>,
    }

    impl Bench {
        fn new() -> Self {
            let alone = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            let mut cx = TestAppContext::single();
            let window = open_pad(&mut cx);
            let (jobs, rx) = mpsc::unbounded();
            let meta = DriverMeta {
                app_name: "test".into(),
                app_version: "0".into(),
            };
            cx.update(|cx| handlers::spawn(cx, meta, rx));
            Self {
                cx,
                window,
                jobs,
                _alone: alone,
            }
        }

        fn send(&self, method: &str, params: Value) -> oneshot::Receiver<RpcResponse> {
            let (reply, answer) = oneshot::channel();
            let request = RpcRequest::new(1, method, params);
            self.jobs.unbounded_send((request, reply)).unwrap();
            self.cx.run_until_parked();
            answer
        }

        #[track_caller]
        fn ask(&self, method: &str, params: Value) -> Value {
            let mut answer = self.send(method, with_token(params));
            let answer = answer.try_recv().unwrap().expect("no answer yet");
            answer
                .result
                .unwrap_or_else(|| panic!("{method}: {:?}", answer.error))
        }

        #[track_caller]
        fn refused(&self, method: &str, params: Value) -> (ErrorKind, String) {
            let mut answer = self.send(method, with_token(params));
            let answer = answer.try_recv().unwrap().expect("no answer yet");
            let error = answer
                .error
                .unwrap_or_else(|| panic!("{method} was accepted: {:?}", answer.result));
            (error.data.unwrap().kind, error.message)
        }

        fn wait(&self, ms: u64) {
            self.cx.executor().advance_clock(Duration::from_millis(ms));
            self.cx.run_until_parked();
        }

        fn pad(&self) -> Entity<Pad> {
            self.cx.update(|cx| self.window.entity(cx)).unwrap()
        }

        /// What reached the app since the last call.
        fn seen(&self) -> Vec<String> {
            let pad = self.pad();
            self.cx
                .update(|cx| pad.update(cx, |pad, _| std::mem::take(&mut pad.seen)))
        }

        fn close_window(&mut self) {
            self.cx
                .update(|cx| {
                    self.window
                        .update(cx, |_, window, _| window.remove_window())
                })
                .unwrap();
            self.cx.run_until_parked();
        }
    }

    fn with_token(mut params: Value) -> Value {
        params["token"] = json!("t");
        params
    }

    fn open_pad(cx: &mut TestAppContext) -> WindowHandle<Pad> {
        let window = cx.add_window(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Pad {
                focus,
                talk_focus: cx.focus_handle(),
                seen: Vec::new(),
            }
        });
        cx.run_until_parked();
        window
    }

    #[test]
    fn a_key_stays_down_until_key_up() {
        let bench = Bench::new();
        bench.ask("key_down", json!({"combo": "space"}));
        bench.wait(200);
        assert_eq!(bench.seen(), ["space down"]);

        let answer = bench.ask("key_up", json!({"combo": "space"}));
        assert_eq!(bench.seen(), ["space up"]);
        assert_eq!(answer, json!({"released": true, "held_ms": 200}));
    }

    #[test]
    fn a_mouse_button_stays_down_until_mouse_up() {
        let bench = Bench::new();
        let answer = bench.ask("mouse_down", json!({"id": "talk"}));
        assert_eq!(answer["pressed"], true);
        assert_eq!(answer["resolved_bounds"]["w"], 100.0);
        bench.wait(200);
        assert_eq!(bench.seen(), ["button down"]);

        let answer = bench.ask("mouse_up", json!({}));
        assert_eq!(bench.seen(), ["click", "button up"]);
        assert_eq!(answer["held_ms"], 200);
    }

    #[test]
    fn what_a_lost_client_left_down_goes_up_by_itself() {
        let bench = Bench::new();
        // Nobody waits for these answers any more.
        drop(bench.send(
            "key_down",
            json!({"token": "t", "combo": "space", "max_ms": 1000}),
        ));
        drop(bench.send(
            "mouse_down",
            json!({"token": "t", "id": "talk", "max_ms": 2000}),
        ));
        bench.wait(999);
        assert_eq!(bench.seen(), ["space down", "button down"]);
        bench.wait(1);
        assert_eq!(bench.seen(), ["space up"]);
        bench.wait(1000);
        assert_eq!(bench.seen(), ["click", "button up"]);

        let (kind, message) = bench.refused("key_up", json!({"combo": "space"}));
        assert_eq!(kind, ErrorKind::Internal);
        assert!(message.contains("not down"), "{message}");
        bench.refused("mouse_up", json!({}));
        assert!(bench.seen().is_empty());
    }

    #[test]
    fn the_limit_of_an_earlier_press_does_not_end_a_later_one() {
        let bench = Bench::new();
        bench.ask("key_down", json!({"combo": "space", "max_ms": 1000}));
        bench.wait(500);
        bench.ask("key_up", json!({"combo": "space"}));
        bench.ask("key_down", json!({"combo": "space", "max_ms": 1000}));
        bench.wait(999);
        assert_eq!(bench.seen(), ["space down", "space up", "space down"]);
        bench.wait(1);
        assert_eq!(bench.seen(), ["space up"]);
    }

    #[test]
    fn the_end_of_a_hold_does_not_release_a_later_press() {
        let bench = Bench::new();
        for (down, up, params) in [
            ("key_down", "key_up", json!({"combo": "space"})),
            ("mouse_down", "mouse_up", json!({"id": "talk"})),
        ] {
            let press = |number: &Value| {
                let mut params = params.clone();
                params["press"] = number.clone();
                params
            };
            let first = bench.ask(down, params.clone())["press"].clone();
            bench.ask(up, params.clone());
            let second = bench.ask(down, params.clone())["press"].clone();
            assert!(first.is_u64() && second.is_u64() && first != second);
            bench.seen();

            let (kind, message) = bench.refused(up, press(&first));
            assert_eq!(kind, ErrorKind::Internal);
            assert!(message.contains("another press"), "{message}");
            assert!(bench.seen().is_empty(), "{up} reached the app");

            bench.ask(up, press(&second));
            assert!(!bench.seen().is_empty());
            let (_, message) = bench.refused(up, press(&second));
            assert!(message.contains("not down"), "{message}");
        }
    }

    #[test]
    fn a_closed_window_takes_its_input_along() {
        let mut bench = Bench::new();
        bench.ask("key_down", json!({"combo": "space", "max_ms": 1000}));
        bench.ask("mouse_down", json!({"id": "talk", "max_ms": 1000}));
        bench.close_window();
        bench.refused("key_up", json!({"combo": "space"}));
        bench.refused("mouse_up", json!({}));

        bench.window = open_pad(&mut bench.cx);
        bench.ask("key_down", json!({"combo": "space"}));
        bench.ask("mouse_down", json!({"id": "talk"}));
        bench.wait(1000);
        assert_eq!(bench.seen(), ["space down", "button down"]);
    }

    #[test]
    fn a_key_may_close_the_window() {
        let mut bench = Bench::new();
        bench.ask("key", json!({"combo": "escape"}));
        let (kind, _) = bench.refused("key", json!({"combo": "x"}));
        assert_eq!(kind, ErrorKind::WindowNotFound);

        bench.window = open_pad(&mut bench.cx);
        bench.ask("key_down", json!({"combo": "escape", "max_ms": 1000}));
        bench.refused("key_up", json!({"combo": "escape"}));
        bench.wait(1000);
    }

    #[test]
    fn key_and_type_let_go_of_every_key() {
        let bench = Bench::new();
        bench.ask("key", json!({"combo": "space"}));
        assert_eq!(bench.seen(), ["space down", "space up"]);
        bench.ask("type_text", json!({"text": "ab"}));
        assert_eq!(bench.seen(), ["a down", "a up", "b down", "b up"]);
    }

    /// gpui clicks a focused button when the key goes up.
    #[test]
    fn a_key_clicks_the_focused_button() {
        let bench = Bench::new();
        bench.ask("focus", json!({"id": "talk"}));
        bench.seen();
        bench.ask("key", json!({"combo": "enter"}));
        assert_eq!(bench.seen(), ["enter down", "click", "enter up"]);
    }

    #[test]
    fn what_is_down_cannot_be_pressed_again() {
        let bench = Bench::new();
        bench.ask("key_down", json!({"combo": "space"}));
        bench.ask("mouse_down", json!({"id": "talk"}));
        bench.seen();
        for (method, params) in [
            ("key_down", json!({"combo": "ctrl-space"})),
            ("key", json!({"combo": "space"})),
            ("type_text", json!({"text": "a b"})),
            ("mouse_down", json!({"id": "other"})),
            ("click", json!({"id": "talk"})),
            ("focus", json!({"id": "talk"})),
        ] {
            let (kind, message) = bench.refused(method, params);
            assert_eq!(kind, ErrorKind::Internal, "{method}");
            assert!(message.contains("already down"), "{method}: {message}");
        }
        assert!(bench.seen().is_empty());

        // Other keys and buttons still work.
        bench.ask("key", json!({"combo": "x"}));
        bench.ask("click", json!({"id": "talk", "button": "right"}));
        assert_eq!(bench.seen()[..2], ["x down", "x up"]);
    }

    #[test]
    fn the_pointer_moves_with_the_button_down() {
        let bench = Bench::new();
        bench.ask("scroll", json!({"id": "other", "delta_y": 1.0}));
        assert_eq!(bench.seen(), ["move with None"]);
        bench.ask("mouse_down", json!({"id": "talk"}));
        bench.ask("scroll", json!({"id": "other", "delta_y": 1.0}));
        assert_eq!(bench.seen(), ["button down", "move with Some(Left)"]);
    }

    #[test]
    fn a_press_that_fails_leaves_nothing_down() {
        let bench = Bench::new();
        let (kind, _) = bench.refused("mouse_down", json!({"id": "gone"}));
        assert_eq!(kind, ErrorKind::ElementNotFound);
        let (kind, _) = bench.refused("key_down", json!({"combo": "ctrl"}));
        assert_eq!(kind, ErrorKind::Unsupported);
        for max_ms in [0, 600_001] {
            let (_, message) =
                bench.refused("key_down", json!({"combo": "space", "max_ms": max_ms}));
            assert!(message.contains("max_ms"), "{message}");
            bench.refused("mouse_down", json!({"id": "talk", "max_ms": max_ms}));
        }
        assert!(bench.seen().is_empty());
        bench.refused("mouse_up", json!({}));
        bench.refused("key_up", json!({"combo": "ctrl"}));
    }
}
