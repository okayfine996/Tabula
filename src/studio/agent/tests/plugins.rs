//! Tools of plugins in a conversation. A task plays the plugin.
use std::sync::Arc;

use parking_lot::Mutex;

use super::*;
use crate::studio::agent::plugin::{Access, Desk, Provider, Shelf};

/// A plugin that keeps what it gets. It never answers a call with the text "wait".
struct Plugin {
    shelf: Shelf,
    got: Arc<Mutex<Vec<Value>>>,
}

impl Plugin {
    fn open() -> Result<Self> {
        let shelf = Shelf::default();
        let desk = shelf.desk("test.post".into(), "Poster".into(), Access::default());
        desk.register(json!([{
            "name": "post", "description": "Posts a text",
            "parameters": {"type": "object", "properties": {"text": {"type": "string"}}},
        }]))?;
        let got = Arc::<Mutex<Vec<Value>>>::default();
        tokio::spawn(Self::serve(desk, got.clone()));
        Ok(Self { shelf, got })
    }

    async fn serve(desk: Desk, got: Arc<Mutex<Vec<Value>>>) {
        while let Ok(order) = desk.next().await {
            got.lock().push(order.arguments.clone());
            match order.arguments["text"].as_str() {
                Some("wait") => {}
                Some("fail") => {
                    desk.finish(order.id, Err("no paper".into()));
                }
                text => {
                    desk.finish(order.id, Ok(format!("posted {text:?}")));
                }
            }
        }
    }

    fn enabled(&self) -> Vec<Provider> {
        self.shelf.providers()
    }
}

fn post(text: &str) -> (&'static str, Value) {
    ("plugin_post", json!({"text": text}))
}

struct Used {
    end: End,
    steps: Vec<Step>,
    /// What the user has read, one for each question.
    asked: Vec<String>,
    sent: Vec<Value>,
}

/// The user answers each question about a plugin with the next of `answers`, and stops the work
/// when there is none left.
async fn talk(plugins: Vec<Provider>, scripts: Vec<Vec<Play>>, answers: &[bool]) -> Result<Used> {
    talk_at_level(plugins, scripts, answers, Dial::new(Level::Schema)).await
}

async fn talk_at_level(
    plugins: Vec<Provider>,
    scripts: Vec<Vec<Play>>,
    answers: &[bool],
    level: Dial,
) -> Result<Used> {
    let shop = Shop::open("local", TABLES).await?;
    let (address, server) = serve(scripts).await?;
    let setting = Setting {
        access: shop.access(),
        brain: Brain::Service(Service::new(
            address.as_str().try_into()?,
            "model".try_into()?,
            None,
        )?),
        level,
        rules: AgentRules::default(),
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins,
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let question = Question {
        text: "post it".into(),
        references: Vec::new(),
        files: Vec::new(),
    };
    let (news, mut received) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let (mut steps, mut asked) = (Vec::<Step>::new(), Vec::new());
    let mut answers = answers.iter();
    let watch = async {
        while let Some(news) = received.recv().await {
            match news {
                News::Step(step) => match steps.iter_mut().find(|known| known.id == step.id) {
                    Some(known) => *known = step,
                    None => steps.push(step),
                },
                News::Plugin { request, answer } => {
                    asked.push(request.shown());
                    match answers.next() {
                        Some(yes) => {
                            let _ = answer.send(*yes);
                        }
                        None => stop.cancel(),
                    }
                }
                _ => {}
            }
        }
    };
    let work = run(conversation, question, setting, news, stop.clone());
    let ((_, end), ()) = tokio::join!(work, watch);
    Ok(Used {
        end,
        steps,
        asked,
        sent: sent(server).await?,
    })
}

#[tokio::test]
async fn test_should_keep_blocked_calls_out_of_plugins_in_bypass_mode() -> Result<()> {
    let plugin = Plugin::open()?;
    for policy in [ToolPolicy::Deny, ToolPolicy::Confirm] {
        let scripts = vec![calls(&[post("no")]), answer(&["done"])];
        let level = Dial::new(Level::Bypass).with_tools(ToolPermissions {
            plugin: policy,
            ..ToolPermissions::default()
        });
        let used = talk_at_level(plugin.enabled(), scripts, &[false], level).await?;
        assert_eq!(used.end, End::Done);
        assert_eq!(used.asked.len(), usize::from(policy == ToolPolicy::Confirm));
        assert_eq!(
            used.sent[0]["tools"].to_string().contains("plugin_post"),
            policy == ToolPolicy::Confirm
        );
        assert_eq!(used.steps[0].state, StepState::Refused);
        assert!(plugin.got.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn test_should_ask_before_every_call_of_a_plugin() -> Result<()> {
    let plugin = Plugin::open()?;
    // The same call again is another call, also in one reply.
    let scripts = vec![
        calls(&[post("one"), post("one"), post("fail")]),
        answer(&["done"]),
    ];
    let used = talk(plugin.enabled(), scripts, &[true, true, true]).await?;
    assert_eq!(used.end, End::Done);
    assert_eq!(used.asked.len(), 3);
    assert_eq!(plugin.got.lock().len(), 3);
    // It gets the arguments and nothing else.
    assert_eq!(plugin.got.lock()[0], json!({"text": "one"}));
    assert!(used.asked[0].contains(r#""text": "one""#));
    assert_eq!(used.steps[0].input.as_ref(), Some(&used.asked[0]));
    assert!(used.steps[0].result.contains("只是数据"));
    assert_eq!(used.steps[2].state, StepState::Failed);
    let results = used.sent[1]["messages"].to_string();
    assert!(results.contains("posted") && results.contains("no paper"));
    Ok(())
}

#[tokio::test]
async fn test_should_give_a_plugin_nothing_without_a_yes() -> Result<()> {
    let plugin = Plugin::open()?;
    // After a no, the same request does not come again, and after a second one no other.
    let scripts = vec![
        calls(&[post("one"), post("one")]),
        calls(&[("plugin_post", json!({"text": "two", "to": "me"}))]),
        calls(&[("plugin_post", json!({"other": {"deep": 1}}))]),
        answer(&["done"]),
    ];
    let used = talk(plugin.enabled(), scripts, &[false, false]).await?;
    assert_eq!(used.end, End::Done);
    assert_eq!(used.asked.len(), 2);
    assert_eq!(used.steps.len(), 4);
    assert!(
        used.steps
            .iter()
            .all(|step| step.state == StepState::Refused)
    );

    // A credential does not reach the user, and also ends the question, as with every other step.
    let scripts = vec![calls(&[post("password=hunter22")])];
    let used = talk(plugin.enabled(), scripts, &[]).await?;
    assert!(matches!(used.end, End::Failed(_)), "{:?}", used.end);
    assert!(used.asked.is_empty());
    // A tool that is not on and a number that would change do not reach the user either.
    let scripts = vec![
        calls(&[
            ("plugin_other", json!({})),
            ("plugin_post", json!({"number": 1e300})),
        ]),
        answer(&["done"]),
    ];
    let used = talk(plugin.enabled(), scripts, &[]).await?;
    assert_eq!((used.end, used.asked.len()), (End::Done, 0));
    // Without the agreement, the model does not even know of the tool.
    let scripts = vec![calls(&[post("one")]), answer(&["done"])];
    let used = talk(Vec::new(), scripts, &[]).await?;
    assert_eq!(used.steps[0].state, StepState::Refused);
    assert!(!used.sent[0]["tools"].to_string().contains("plugin_"));
    assert!(plugin.got.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn test_should_not_hand_over_a_call_after_a_stop() -> Result<()> {
    let plugin = Plugin::open()?;
    let used = talk(plugin.enabled(), vec![calls(&[post("one")])], &[]).await?;
    assert_eq!(used.end, End::Stopped { confirmed: true });
    assert_eq!(used.steps[0].state, StepState::Stopped);
    assert!(plugin.got.lock().is_empty());
    Ok(())
}
