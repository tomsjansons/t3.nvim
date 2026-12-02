//! `secret.card` and `secret.answer`: an agent's secret request, read and answered through
//! T3's WebSocket RPC by the daemon's ops (MCP has no way to answer one).
//!
//! Only this machine's cards: a linked machine's T3 isn't reachable over the RPC with the
//! local session (its cards are answered in the T3 app). Which cards are open comes from the
//! transcript the hub already follows ([`crate::follow::track_secret`]), listed by
//! `questions`.
use crate::calls::{Call, Reply};
use crate::io::{ErrorInfo, Op};
use crate::Hub;
use chrono::TimeZone;
use t3code_nvim_model::ThreadKey;
use t3code_nvim_proto::secret::{SecretAnswer, SecretAnswerParams, SecretAsk, SecretCard, SecretCardParams};
use t3code_nvim_proto::{ErrorKind, ProtoError};

impl<Tz: TimeZone> Hub<Tz> {
    /// The key's open secret cards, as its follower saw them (none when nothing follows it).
    pub(crate) fn open_secrets(&self, key: &ThreadKey) -> Vec<SecretAsk> {
        self.follows.get(key).map(|f| f.secrets.values().cloned().collect()).unwrap_or_default()
    }

    /// Refuse a card this daemon can't reach: one on a linked machine.
    fn secret_reachable(&self, key: &ThreadKey) -> Result<(), ProtoError> {
        let env = self.env_of(key.env());
        if env.local {
            return Ok(());
        }
        Err(ProtoError::new(
            ErrorKind::BadRequest,
            format!("secret requests on {} can only be answered in the T3 app (:T3Open): t3code-nvim reaches that machine through MCP, which can't answer them", env.label),
        ))
    }

    pub(crate) fn secret_card(&mut self, reply: Reply, p: SecretCardParams) {
        if let Err(e) = self.secret_reachable(&p.key) {
            return self.reply_err(&reply, e);
        }
        let op = Op::SecretCard { thread_id: p.thread_id, item_id: p.item_id.clone() };
        self.op(op, Call::Secret { reply, key: p.key, item_id: p.item_id, answer: None });
    }

    pub(crate) fn secret_answer(&mut self, reply: Reply, p: SecretAnswerParams) {
        if let Err(e) = self.secret_reachable(&p.key) {
            return self.reply_err(&reply, e);
        }
        if let Some(why) = p.answer.problem() {
            return self.reply_err(&reply, ProtoError::bad_request(format!("secret.answer: {why}")));
        }
        let done = match p.answer {
            SecretAnswer::Decline => "declined",
            SecretAnswer::Save { .. } => "saved",
        };
        let op = Op::SecretAnswer { thread_id: p.thread_id, item_id: p.item_id.clone(), answer: p.answer };
        self.op(op, Call::Secret { reply, key: p.key, item_id: p.item_id, answer: Some(done) });
    }

    pub(crate) fn secret_done(
        &mut self,
        reply: Reply,
        key: ThreadKey,
        item_id: String,
        answer: Option<&'static str>,
        result: Result<String, ErrorInfo>,
    ) {
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                // answered elsewhere meanwhile, or its run ended: it isn't open any more
                if e.kind == ErrorKind::T3
                    && (e.message.contains("already answered")
                        || e.message.contains("no longer exists")
                        || e.message.contains("has stopped"))
                {
                    self.forget_secret(&key, &item_id);
                }
                return self.reply_err(&reply, e.to_proto());
            }
        };
        match answer {
            None => match serde_json::from_str::<SecretCard>(&result) {
                Ok(card) => {
                    if card.status != "pending" {
                        self.forget_secret(&key, &item_id);
                    }
                    self.reply_with(&reply, &card)
                }
                Err(e) => {
                    self.reply_err(&reply, ProtoError::t3("orchestration.getTurnItem", format!("secret card: {e}")))
                }
            },
            Some(done) => {
                self.forget_secret(&key, &item_id);
                self.bump(&key);
                self.info(reply.client, Some(&key), format!("secret {done}"));
                self.reply_ok(&reply, crate::io::empty());
            }
        }
    }

    fn forget_secret(&mut self, key: &ThreadKey, item_id: &str) {
        if let Some(f) = self.follows.get_mut(key) {
            f.secrets.remove(item_id);
        }
    }
}
