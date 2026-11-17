//! Request dispatch: one match arm per method, each enforcing the rules the
//! domain layer declares and broadcasting the events the change implies.
//!
//! The whole match runs under the single server lock, so a request is applied
//! atomically: nothing observes a half-finished join, and the events that follow
//! describe the state that the reply describes.

use zoom_core::call::{Call, CallDirection};
use zoom_core::chat::ChatMessage;
use zoom_core::clip::Clip;
use zoom_core::error::{CoreError, CoreResult};
use zoom_core::id::{CallId, ClipId, MeetingNumber, MessageId, NoteId, UserId};
use zoom_core::meeting::{Meeting, MeetingState, ScheduleKind};
use zoom_core::note::Note;
use zoom_core::participant::{MeetingRole, Participant, ParticipationState};
use zoom_core::user::{Role, User};
use zoom_json::Json;
use zoom_proto::{Event, Frame, Method, ParticipantRef, ProtoError, Reply, Request};

use crate::session::Session;
use crate::{lock, Server, State};

/// Turn a domain error into the wire error the client sees.
fn remote(err: CoreError) -> ProtoError {
    ProtoError::remote(err.code(), err.to_string())
}

impl Server {
    pub(crate) fn dispatch(&self, session: u64, request: Request) -> Reply {
        let Request { id, method } = request;
        match self.run(session, method) {
            Ok(result) => Reply::ok(id, result),
            Err(err) => Reply::error(id, remote(err)),
        }
    }

    fn run(&self, session: u64, method: Method) -> CoreResult<Json> {
        let mut state = lock(&self.inner.state);
        let now = self.inner.clock.now_millis();
        let token = self.next_token();

        match method {
            // ---- accounts -------------------------------------------------
            Method::Register {
                email,
                display_name,
                password,
            } => {
                if password.len() < 8 {
                    return Err(CoreError::invalid(
                        "a password must be at least 8 characters",
                    ));
                }
                let normalised = zoom_core::validate_email(&email)?;
                if state.store.user_by_email(&normalised).is_some() {
                    return Err(CoreError::conflict(
                        "that email address is already registered",
                    ));
                }
                let id = UserId::parse(&format!("u-{}", zoom_crypto::random_id(9)))?;
                let pmi = fresh_personal_number(&state, token);
                let hash = zoom_crypto::hash_password(&password)
                    .map_err(|e| CoreError::invalid(format!("cannot hash the password: {e}")))?;
                let user = User::new(id.clone(), &email, &display_name, hash, pmi, Role::Member, now)?;
                let public = user.to_public_json();
                state.store.insert_user(user)?;
                set_session_user(&mut state, session, id);
                Ok(Json::object([("user", public)]))
            }

            Method::Login { email, password } => {
                let user = state
                    .store
                    .user_by_email(&email)
                    .ok_or_else(|| CoreError::forbidden("no account with that email"))?
                    .clone();
                if !user.active {
                    return Err(CoreError::forbidden("the account is disabled"));
                }
                if !zoom_crypto::verify_password(&password, &user.password_hash) {
                    return Err(CoreError::forbidden("the password is incorrect"));
                }
                let public = user.to_public_json();
                set_session_user(&mut state, session, user.id.clone());
                Ok(Json::object([("user", public)]))
            }

            Method::Logout => {
                if let Some(s) = state.sessions.get_mut(&session) {
                    s.user = None;
                }
                Ok(Json::empty_object())
            }

            Method::WhoAmI => {
                let who = require_user(&state, session)?;
                let user = state
                    .store
                    .user(&who)
                    .ok_or_else(|| CoreError::not_found("no such user"))?;
                Ok(Json::object([("user", user.to_public_json())]))
            }

            Method::UpdateProfile { display_name, email } => {
                let who = require_user(&state, session)?;
                let user = state
                    .store
                    .user_mut(&who)
                    .ok_or_else(|| CoreError::not_found("no such user"))?;
                user.update_profile(display_name.as_deref(), email.as_deref())?;
                let public = user.to_public_json();
                // Keep the index consistent when the email changed.
                let updated = user.clone();
                if email.is_some() {
                    state.store.update_user(updated)?;
                }
                Ok(Json::object([("user", public)]))
            }

            // ---- meetings -------------------------------------------------
            Method::ScheduleMeeting {
                topic,
                passcode,
                scheduled_for,
                duration_minutes,
                options,
            } => {
                let host = require_user(&state, session)?;
                let number = fresh_meeting_number(&state, token);
                let meeting = Meeting::new(
                    number,
                    host,
                    &topic,
                    passcode.as_deref(),
                    ScheduleKind::Scheduled,
                    options,
                    scheduled_for,
                    duration_minutes,
                    now,
                )?;
                let json = meeting.to_json();
                state.store.insert_meeting(meeting)?;
                Ok(Json::object([("meeting", json)]))
            }

            Method::StartInstantMeeting {
                topic,
                passcode,
                options,
            } => {
                let host = require_user(&state, session)?;
                let number = fresh_meeting_number(&state, token);
                let mut meeting = Meeting::new(
                    number,
                    host.clone(),
                    &topic,
                    passcode.as_deref(),
                    ScheduleKind::Instant,
                    options,
                    now,
                    default_duration_minutes(),
                    now,
                )?;
                meeting.start(now)?;
                let meeting_json = meeting.to_json();
                state.store.insert_meeting(meeting)?;

                let participant = join_as_host(&mut state, session, number, &host, now, token)?;
                state.sessions.entry(session).and_modify(|s| {
                    s.joined.insert(number);
                });
                broadcast(
                    &state,
                    number,
                    Event::MeetingStarted { number },
                    Some(session),
                );
                Ok(Json::object([
                    ("meeting", meeting_json),
                    ("participant", participant.to_json()),
                ]))
            }

            Method::StartMeeting { number } => {
                let who = require_user(&state, session)?;
                let meeting = state
                    .store
                    .meeting_mut(number)
                    .ok_or_else(|| CoreError::not_found("no such meeting"))?;
                if meeting.host != who {
                    return Err(CoreError::forbidden("only the host may start the meeting"));
                }
                meeting.start(now)?;
                let meeting_json = meeting.to_json();
                let participant = join_as_host(&mut state, session, number, &who, now, token)?;
                state.sessions.entry(session).and_modify(|s| {
                    s.joined.insert(number);
                });
                broadcast(
                    &state,
                    number,
                    Event::MeetingStarted { number },
                    Some(session),
                );
                Ok(Json::object([
                    ("meeting", meeting_json),
                    ("participant", participant.to_json()),
                ]))
            }

            Method::GetMeeting { number } => {
                let meeting = state
                    .store
                    .meeting(number)
                    .ok_or_else(|| CoreError::not_found("no such meeting"))?;
                let meeting_json = meeting.to_json();
                let participants = roster_json(&state, number);
                Ok(Json::object([
                    ("meeting", meeting_json),
                    ("participants", participants),
                ]))
            }

            Method::ListMeetings => {
                let who = require_user(&state, session)?;
                let attached: Vec<MeetingNumber> = state
                    .sessions
                    .get(&session)
                    .map(|s| s.joined.iter().copied().collect())
                    .unwrap_or_default();
                let list: Vec<Json> = state
                    .store
                    .meetings()
                    .filter(|m| m.host == who || attached.contains(&m.number))
                    .map(Meeting::to_json)
                    .collect();
                Ok(Json::object([("meetings", Json::Array(list))]))
            }

            Method::EndMeeting { number } => {
                require_privileged(&state, session, number)?;
                let meeting = state
                    .store
                    .meeting_mut(number)
                    .ok_or_else(|| CoreError::not_found("no such meeting"))?;
                meeting.end(now)?;
                let meeting_json = meeting.to_json();
                if let Some(roster) = state.store.roster_mut(number) {
                    for p in roster.iter_mut() {
                        if p.state != ParticipationState::Left {
                            let _ = p.leave(now);
                        }
                    }
                }
                // Broadcast before dropping the membership: `broadcast` reaches
                // a session through its joined set, so clearing that first would
                // leave every participant uninformed. The host already has its
                // reply, so it is skipped.
                broadcast(&state, number, Event::MeetingEnded { number }, Some(session));
                clear_meeting_membership(&mut state, number);
                Ok(Json::object([("meeting", meeting_json)]))
            }

            Method::JoinMeeting {
                number,
                passcode,
                display_name,
            } => {
                let meeting = state
                    .store
                    .meeting(number)
                    .ok_or_else(|| CoreError::not_found("no such meeting"))?
                    .clone();
                meeting.check_join(passcode.as_deref())?;

                let who = sender_id(&state, session);
                let is_host = who == meeting.host;
                let name = match (&display_name, state.store.user(&who)) {
                    (Some(n), _) => n.clone(),
                    (None, Some(u)) => u.display_name.clone(),
                    (None, None) => format!("Guest {}", &who.as_str()[..who.as_str().len().min(6)]),
                };

                let entry_policy = meeting.options;
                let existing = roster_index_by_user(&state, number, &who);
                if let Some(idx) = existing {
                    if state.store.roster(number)[idx].state != ParticipationState::Left {
                        // Already present: refresh the entry policy and admit a
                        // host who was perhaps still in the waiting room.
                        let roster = state.store.roster_mut(number).expect("meeting exists");
                        let participant = &mut roster[idx];
                        participant.apply_entry_policy(
                            entry_policy.mute_on_entry,
                            if is_host {
                                entry_policy.host_video
                            } else {
                                entry_policy.participant_video
                            },
                        );
                        if is_host {
                            participant.admit(now)?;
                        }
                        let waiting = participant.state != ParticipationState::Joined;
                        let json = participant.to_json();
                        state.sessions.entry(session).and_modify(|s| {
                            s.joined.insert(number);
                        });
                        return Ok(Json::object([
                            ("participant", json),
                            ("waiting", Json::Bool(waiting)),
                        ]));
                    }
                    // A participant who had left: drop the stale entry so a
                    // fresh join starts from a clean record.
                    if let Some(roster) = state.store.roster_mut(number) {
                        roster.remove(idx);
                    }
                }

                let role = if is_host {
                    MeetingRole::Host
                } else {
                    MeetingRole::Participant
                };
                let mut participant = Participant::new(Some(who.clone()), &name, role)?;
                participant.apply_entry_policy(
                    entry_policy.mute_on_entry,
                    if is_host {
                        entry_policy.host_video
                    } else {
                        entry_policy.participant_video
                    },
                );

                let waiting = !is_host && meeting.options.waiting_room;
                if waiting {
                    participant.wait();
                } else {
                    participant.admit(now)?;
                }
                let json = participant.to_json();
                let waiting_peer = ParticipantRef::User(who.clone());
                state.store.push_participant(number, participant)?;
                state.sessions.entry(session).and_modify(|s| {
                    s.joined.insert(number);
                });

                // A host arriving at a not-yet-started scheduled meeting starts it.
                if is_host {
                    if let Some(m) = state.store.meeting_mut(number) {
                        if m.state == MeetingState::Waiting {
                            m.start(now)?;
                            broadcast(
                                &state,
                                number,
                                Event::MeetingStarted { number },
                                Some(session),
                            );
                        }
                    }
                }

                if waiting {
                    broadcast(
                        &state,
                        number,
                        Event::ParticipantWaiting {
                            number,
                            peer: waiting_peer,
                        },
                        Some(session),
                    );
                } else {
                    let participant = state
                        .store
                        .roster(number)
                        .iter()
                        .find(|p| p.user.as_ref() == Some(&who))
                        .cloned()
                        .expect("just pushed");
                    broadcast(
                        &state,
                        number,
                        Event::ParticipantJoined {
                            number,
                            participant,
                        },
                        Some(session),
                    );
                }
                Ok(Json::object([
                    ("participant", json),
                    ("waiting", Json::Bool(waiting)),
                ]))
            }

            Method::LeaveMeeting { number } => {
                let idx = self_index(&state, session, number)
                    .ok_or_else(|| CoreError::forbidden("you are not in this meeting"))?;
                let peer = ParticipantRef::User(sender_id(&state, session));
                if let Some(roster) = state.store.roster_mut(number) {
                    let _ = roster[idx].leave(now);
                }
                if let Some(s) = state.sessions.get_mut(&session) {
                    s.joined.remove(&number);
                }
                broadcast(
                    &state,
                    number,
                    Event::ParticipantLeft { number, peer },
                    Some(session),
                );
                Ok(Json::empty_object())
            }

            Method::ListParticipants { number } => {
                Ok(Json::object([("participants", roster_json(&state, number))]))
            }

            Method::AdmitParticipant { number, peer } => {
                require_privileged(&state, session, number)?;
                let idx = find_by_ref(&state, number, &peer)
                    .ok_or_else(|| CoreError::not_found("no such participant"))?;
                let participant = {
                    let roster = state.store.roster_mut(number).expect("meeting exists");
                    roster[idx].admit(now)?;
                    roster[idx].clone()
                };
                admit_session_for(&mut state, number, &participant);
                broadcast(
                    &state,
                    number,
                    Event::ParticipantJoined {
                        number,
                        participant,
                    },
                    None,
                );
                Ok(Json::object([(
                    "participant",
                    state.store.roster(number)[idx].to_json(),
                )]))
            }

            Method::RemoveParticipant { number, peer } => {
                require_privileged(&state, session, number)?;
                let idx = find_by_ref(&state, number, &peer)
                    .ok_or_else(|| CoreError::not_found("no such participant"))?;
                let target = {
                    let roster = state.store.roster_mut(number).expect("meeting exists");
                    let _ = roster[idx].leave(now);
                    roster[idx].clone()
                };
                // Detach any session acting as that participant.
                let who = target.user.clone();
                for s in state.sessions.values_mut() {
                    if who.as_ref().is_some_and(|w| s.sender_id(0) == *w) {
                        s.joined.remove(&number);
                    }
                }
                broadcast(
                    &state,
                    number,
                    Event::ParticipantLeft { number, peer },
                    None,
                );
                Ok(Json::empty_object())
            }

            Method::MuteParticipant {
                number,
                peer,
                muted,
            } => {
                require_privileged(&state, session, number)?;
                let idx = find_by_ref(&state, number, &peer)
                    .ok_or_else(|| CoreError::not_found("no such participant"))?;
                let roster = state.store.roster_mut(number).expect("meeting exists");
                roster[idx].set_muted(muted);
                Ok(Json::object([("participant", roster[idx].to_json())]))
            }

            Method::SetOwnMedia {
                number,
                muted,
                video,
            } => {
                let idx = require_joined(&state, session, number)?;
                let roster = state.store.roster_mut(number).expect("meeting exists");
                roster[idx].set_muted(muted);
                roster[idx].set_video(video);
                Ok(Json::object([("participant", roster[idx].to_json())]))
            }

            Method::RaiseHand { number, raised } => {
                let idx = require_joined(&state, session, number)?;
                let roster = state.store.roster_mut(number).expect("meeting exists");
                roster[idx].hand_raised = raised;
                Ok(Json::object([("participant", roster[idx].to_json())]))
            }

            Method::SetScreenShare { number, sharing } => {
                let idx = require_joined(&state, session, number)?;
                let allow = state
                    .store
                    .meeting(number)
                    .expect("meeting exists")
                    .options
                    .allow_screen_share;
                if sharing && !allow {
                    return Err(CoreError::forbidden("screen sharing is disabled for this meeting"));
                }
                let roster = state.store.roster_mut(number).expect("meeting exists");
                roster[idx].screen_sharing = sharing;
                Ok(Json::object([("participant", roster[idx].to_json())]))
            }

            // ---- in-meeting chat ------------------------------------------
            Method::SendChat { number, to, body } => {
                let idx = require_joined(&state, session, number)?;
                let allow_chat = state
                    .store
                    .meeting(number)
                    .expect("meeting exists")
                    .options
                    .allow_chat;
                if !allow_chat {
                    return Err(CoreError::forbidden("chat is disabled for this meeting"));
                }
                let who = sender_id(&state, session);
                let sender_name = state.store.roster(number)[idx].display_name.clone();
                let message = ChatMessage::new(
                    MessageId::parse(&zoom_crypto::random_id(9))?,
                    number,
                    who,
                    &sender_name,
                    to,
                    &body,
                    now,
                )?;
                let json = message.to_json();
                state.store.push_message(message.clone())?;
                broadcast(
                    &state,
                    number,
                    Event::ChatReceived { message },
                    Some(session),
                );
                Ok(Json::object([("message", json)]))
            }

            Method::ListChat { number } => {
                let who = sender_id(&state, session);
                let messages: Vec<Json> = state
                    .store
                    .messages(number)
                    .iter()
                    .filter(|m| m.visible_to(&who))
                    .map(ChatMessage::to_json)
                    .collect();
                Ok(Json::object([("messages", Json::Array(messages))]))
            }

            // ---- phone -----------------------------------------------------
            Method::PlaceCall { peer_number } => {
                let who = require_user(&state, session)?;
                let call = Call::new(
                    CallId::parse(&zoom_crypto::random_id(9))?,
                    who.clone(),
                    &peer_number,
                    CallDirection::Outbound,
                    now,
                )?;
                let json = call.to_json();
                state.store.insert_call(call.clone())?;
                send_to_user(
                    &state,
                    &who,
                    Event::CallUpdated { call },
                    Some(session),
                );
                Ok(Json::object([("call", json)]))
            }

            Method::AnswerCall { call } => {
                let who = require_user(&state, session)?;
                let updated = {
                    let call = state
                        .store
                        .call_mut(&call)
                        .ok_or_else(|| CoreError::not_found("no such call"))?;
                    require_call_owner(call, &who)?;
                    call.connect(now)?;
                    call.clone()
                };
                send_to_user(&state, &who, Event::CallUpdated { call: updated.clone() }, None);
                Ok(Json::object([("call", updated.to_json())]))
            }

            Method::DeclineCall { call } => {
                let who = require_user(&state, session)?;
                let updated = {
                    let call = state
                        .store
                        .call_mut(&call)
                        .ok_or_else(|| CoreError::not_found("no such call"))?;
                    require_call_owner(call, &who)?;
                    call.decline(now)?;
                    call.clone()
                };
                send_to_user(&state, &who, Event::CallUpdated { call: updated.clone() }, None);
                Ok(Json::object([("call", updated.to_json())]))
            }

            Method::HangUpCall { call } => {
                let who = require_user(&state, session)?;
                let updated = {
                    let call = state
                        .store
                        .call_mut(&call)
                        .ok_or_else(|| CoreError::not_found("no such call"))?;
                    require_call_owner(call, &who)?;
                    call.hang_up(now)?;
                    call.clone()
                };
                send_to_user(&state, &who, Event::CallUpdated { call: updated.clone() }, None);
                Ok(Json::object([("call", updated.to_json())]))
            }

            Method::TransferCall { call, to } => {
                let who = require_user(&state, session)?;
                let updated = {
                    let call = state
                        .store
                        .call_mut(&call)
                        .ok_or_else(|| CoreError::not_found("no such call"))?;
                    require_call_owner(call, &who)?;
                    call.transfer(&to, now)?;
                    call.clone()
                };
                send_to_user(&state, &who, Event::CallUpdated { call: updated.clone() }, None);
                Ok(Json::object([("call", updated.to_json())]))
            }

            Method::ListCalls => {
                let who = require_user(&state, session)?;
                let calls: Vec<Json> = state
                    .store
                    .calls_for(&who)
                    .iter()
                    .map(|c| c.to_json())
                    .collect();
                Ok(Json::object([("calls", Json::Array(calls))]))
            }

            // ---- notes -----------------------------------------------------
            Method::CreateNote { meeting, body } => {
                let who = require_user(&state, session)?;
                if let Some(number) = meeting {
                    if state.store.meeting(number).is_none() {
                        return Err(CoreError::not_found("no such meeting"));
                    }
                }
                let note = Note::new(
                    NoteId::parse(&zoom_crypto::random_id(9))?,
                    who,
                    meeting,
                    &body,
                    now,
                )?;
                let json = note.to_json();
                state.store.insert_note(note)?;
                Ok(Json::object([("note", json)]))
            }

            Method::ListNotes => {
                let who = require_user(&state, session)?;
                let notes: Vec<Json> = state
                    .store
                    .notes_for(&who)
                    .iter()
                    .map(|n| n.to_json())
                    .collect();
                Ok(Json::object([("notes", Json::Array(notes))]))
            }

            Method::EditNote { note, body } => {
                let who = require_user(&state, session)?;
                let stored = state
                    .store
                    .note_mut(&note)
                    .ok_or_else(|| CoreError::not_found("no such note"))?;
                require_owner(&stored.owner, &who)?;
                stored.edit(&body, now)?;
                Ok(Json::object([("note", stored.to_json())]))
            }

            Method::DeleteNote { note } => {
                let who = require_user(&state, session)?;
                let owner = state
                    .store
                    .note(&note)
                    .ok_or_else(|| CoreError::not_found("no such note"))?
                    .owner
                    .clone();
                require_owner(&owner, &who)?;
                state.store.remove_note(&note)?;
                Ok(Json::empty_object())
            }

            // ---- clips -----------------------------------------------------
            Method::StartClip { meeting, title } => {
                let who = require_user(&state, session)?;
                if let Some(number) = meeting {
                    if state.store.meeting(number).is_none() {
                        return Err(CoreError::not_found("no such meeting"));
                    }
                }
                let clip = Clip::new(
                    ClipId::parse(&zoom_crypto::random_id(9))?,
                    who,
                    meeting,
                    &title,
                    now,
                )?;
                let json = clip.to_json();
                state.store.insert_clip(clip)?;
                Ok(Json::object([("clip", json)]))
            }

            Method::StopClip {
                clip,
                duration_seconds,
                size_bytes,
            } => {
                let who = require_user(&state, session)?;
                let updated = {
                    let stored = state
                        .store
                        .clip_mut(&clip)
                        .ok_or_else(|| CoreError::not_found("no such clip"))?;
                    require_owner(&stored.owner, &who)?;
                    stored.finish_recording(duration_seconds, size_bytes)?;
                    stored.complete()?;
                    stored.clone()
                };
                send_to_user(&state, &who, Event::ClipReady { clip: updated.clone() }, None);
                Ok(Json::object([("clip", updated.to_json())]))
            }

            Method::ListClips => {
                let who = require_user(&state, session)?;
                let clips: Vec<Json> = state
                    .store
                    .clips_for(&who)
                    .iter()
                    .map(|c| c.to_json())
                    .collect();
                Ok(Json::object([("clips", Json::Array(clips))]))
            }

            Method::GetClip { clip } => {
                let who = require_user(&state, session)?;
                let stored = state
                    .store
                    .clip(&clip)
                    .ok_or_else(|| CoreError::not_found("no such clip"))?;
                require_owner(&stored.owner, &who)?;
                Ok(Json::object([("clip", stored.to_json())]))
            }

            Method::Goodbye => Ok(Json::empty_object()),
        }
    }
}

fn default_duration_minutes() -> u32 {
    60
}

// -- small helpers ------------------------------------------------------

fn set_session_user(state: &mut State, session: u64, user: UserId) {
    state
        .sessions
        .entry(session)
        .or_insert_with(|| Session::new(dead_channel()))
        .user = Some(user);
}

/// A channel whose receiver is gone. Only used as a placeholder for a session
/// that is about to be replaced; sending to it is a no-op error we ignore.
fn dead_channel() -> std::sync::mpsc::Sender<Frame> {
    let (tx, _rx) = std::sync::mpsc::channel();
    tx
}

fn sender_id(state: &State, session: u64) -> UserId {
    match state.sessions.get(&session) {
        Some(s) => s.sender_id(session),
        None => UserId::parse(&format!("guest-{session}")).expect("valid guest id"),
    }
}

fn require_user(state: &State, session: u64) -> CoreResult<UserId> {
    state
        .sessions
        .get(&session)
        .and_then(|s| s.user.clone())
        .ok_or_else(|| CoreError::forbidden("sign in first"))
}

fn require_owner(owner: &UserId, who: &UserId) -> CoreResult<()> {
    if owner == who {
        Ok(())
    } else {
        Err(CoreError::forbidden("that belongs to someone else"))
    }
}

fn require_call_owner(call: &Call, who: &UserId) -> CoreResult<()> {
    if &call.user == who {
        Ok(())
    } else {
        Err(CoreError::forbidden("that call belongs to someone else"))
    }
}

fn roster_index_by_user(state: &State, number: MeetingNumber, who: &UserId) -> Option<usize> {
    state
        .store
        .roster(number)
        .iter()
        .position(|p| p.user.as_ref() == Some(who))
}

fn self_index(state: &State, session: u64, number: MeetingNumber) -> Option<usize> {
    let who = sender_id(state, session);
    roster_index_by_user(state, number, &who)
}

fn find_by_ref(state: &State, number: MeetingNumber, peer: &ParticipantRef) -> Option<usize> {
    state.store.roster(number).iter().position(|p| match peer {
        ParticipantRef::User(u) => p.user.as_ref() == Some(u),
        ParticipantRef::Name(n) => &p.display_name == n,
    })
}

fn require_joined(state: &State, session: u64, number: MeetingNumber) -> CoreResult<usize> {
    let idx = self_index(state, session, number)
        .ok_or_else(|| CoreError::forbidden("you are not in this meeting"))?;
    if state.store.roster(number)[idx].state != ParticipationState::Joined {
        return Err(CoreError::forbidden("you are still in the waiting room"));
    }
    Ok(idx)
}

fn require_privileged(state: &State, session: u64, number: MeetingNumber) -> CoreResult<usize> {
    let idx = require_joined(state, session, number)?;
    if !state.store.roster(number)[idx].role.is_privileged() {
        return Err(CoreError::forbidden("only the host or a cohost may do that"));
    }
    Ok(idx)
}

fn roster_json(state: &State, number: MeetingNumber) -> Json {
    Json::Array(
        state
            .store
            .roster(number)
            .iter()
            .filter(|p| p.state != ParticipationState::Left)
            .map(Participant::to_json)
            .collect(),
    )
}

/// Add the host to the roster as an admitted participant, or admit an existing
/// entry. Returns a clone of the participant for the reply.
fn join_as_host(
    state: &mut State,
    session: u64,
    number: MeetingNumber,
    host: &UserId,
    now: i64,
    _token: u64,
) -> CoreResult<Participant> {
    let name = state
        .store
        .user(host)
        .map(|u| u.display_name.clone())
        .unwrap_or_else(|| "Host".to_string());
    let (mute_on_entry, video) = {
        let m = state.store.meeting(number).expect("meeting exists");
        (m.options.mute_on_entry, m.options.host_video)
    };
    let participant = if let Some(idx) = roster_index_by_user(state, number, host) {
        let roster = state.store.roster_mut(number).expect("meeting exists");
        roster[idx].apply_entry_policy(mute_on_entry, video);
        roster[idx].admit(now)?;
        roster[idx].clone()
    } else {
        let mut p = Participant::new(Some(host.clone()), &name, MeetingRole::Host)?;
        p.apply_entry_policy(mute_on_entry, video);
        p.admit(now)?;
        let clone = p.clone();
        state.store.push_participant(number, p)?;
        clone
    };
    state.sessions.entry(session).and_modify(|s| {
        s.joined.insert(number);
    });
    Ok(participant)
}

/// When a waiting participant is admitted, attach any session that acts as them
/// to the meeting.
fn admit_session_for(state: &mut State, number: MeetingNumber, participant: &Participant) {
    let Some(who) = participant.user.clone() else {
        return;
    };
    for s in state.sessions.values_mut() {
        if s.sender_id(0) == who {
            s.joined.insert(number);
        }
    }
}

fn clear_meeting_membership(state: &mut State, number: MeetingNumber) {
    for s in state.sessions.values_mut() {
        s.joined.remove(&number);
    }
}

/// Push an event to every session attached to `number`, optionally skipping one.
fn broadcast(state: &State, number: MeetingNumber, event: Event, except: Option<u64>) {
    for (sid, session) in &state.sessions {
        if Some(*sid) == except || !session.joined.contains(&number) {
            continue;
        }
        let _ = session.sink.send(Frame::Event(event.clone()));
    }
}

/// Push an event to every session signed in as `user`, optionally skipping one.
fn send_to_user(state: &State, user: &UserId, event: Event, except: Option<u64>) {
    for (sid, session) in &state.sessions {
        if Some(*sid) == except {
            continue;
        }
        if session.user.as_ref() == Some(user) {
            let _ = session.sink.send(Frame::Event(event.clone()));
        }
    }
}

/// Pick a meeting number that is not already allocated.
fn fresh_meeting_number(state: &State, token: u64) -> MeetingNumber {
    let seed = zoom_crypto::random_u64() ^ token.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut candidate = MeetingNumber::from_seed(seed);
    for _ in 0..100_000 {
        if !state.store.meeting_number_taken(candidate) {
            return candidate;
        }
        let next = if candidate.value() >= MeetingNumber::MAX {
            MeetingNumber::MIN
        } else {
            candidate.value() + 1
        };
        candidate = MeetingNumber::new(next).expect("in range");
    }
    candidate
}

/// Pick a personal meeting number no user already owns.
fn fresh_personal_number(state: &State, token: u64) -> MeetingNumber {
    let seed = zoom_crypto::random_u64() ^ token.wrapping_mul(0xD1B5_4A32_D192_ED03);
    let mut candidate = MeetingNumber::from_seed(seed);
    for _ in 0..100_000 {
        let taken = state
            .store
            .users()
            .any(|u| u.personal_meeting_number == candidate);
        if !taken {
            return candidate;
        }
        let next = if candidate.value() >= MeetingNumber::MAX {
            MeetingNumber::MIN
        } else {
            candidate.value() + 1
        };
        candidate = MeetingNumber::new(next).expect("in range");
    }
    candidate
}
