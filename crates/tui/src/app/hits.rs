//! What the last frame drew, as click targets: the frame records `(Rect, Target,
//! rows -> stops)` with the scroll already applied, and a click is answered from
//! that record alone, so it is measured against the frame the operator saw.

use super::*;

/// A rectangle of terminal cells, 0-based, the way a mouse report counts them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x: usize,
    pub(crate) y: usize,
    pub(crate) w: usize,
    pub(crate) h: usize,
}

impl Rect {
    pub(crate) fn contains(&self, x: usize, y: usize) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// Which of a pending switch's shortcuts a click hit. The turn's end is what the switch already
/// waits for, so it is no shortcut; the cancel is not a moment at all, and the row that offers it
/// is the one whose wait has no bound on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelWhen {
    NextRound,
    AbortNow,
    Cancel,
}

impl ModelWhen {
    /// The words the status row draws it by, which is what the click's rectangle is read from.
    pub(crate) fn word(self) -> &'static str {
        match self {
            ModelWhen::NextRound => "next round",
            ModelWhen::AbortNow => "abort now",
            ModelWhen::Cancel => "cancel",
        }
    }

    /// The word `/models` takes after the name for the moment, as the daemon parses it. `None` for
    /// the cancel, which names no target and no moment: its line is the two words.
    pub(crate) fn line_word(self) -> Option<&'static str> {
        match self {
            ModelWhen::NextRound => Some("next-round"),
            ModelWhen::AbortNow => Some("now"),
            ModelWhen::Cancel => None,
        }
    }
}

/// A stop no choice owns: a card that draws a sentence under its choices gives that sentence a
/// stop of its own, so the choice above cannot reach down and answer for it.
pub(crate) const NO_CHOICE: usize = usize::MAX;

/// The stop of a decision card's reply box: the three rows it is drawn on are one target, and a
/// click on any of them gives the box the keys (`Target::Decision`). Beside `NO_CHOICE` because the
/// two are the stops a click reads without taking it for a row.
pub(crate) const CARD_FIELD: usize = usize::MAX - 1;

/// What a rectangle on the last frame was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// A surface from the stack, holding the conversation's rectangle.
    Surface(Surface),
    /// The conversation itself; its stops are the edit and write rows (`file_rows`).
    Conversation,
    /// One row of a job's completion notice, over the conversation; its one stop is the
    /// notice's index in `items`. A click opens the notice whole, as a click on an edit row
    /// opens its change.
    Notice,
    /// A row of a call the turn is still drawing; a click does what the same call's row does
    /// once it lands (`Target::Conversation` -> `file_rows`): opens the diff it carries, or says
    /// it has none. The card is below the history, where nothing else in the record reaches.
    LiveCall,
    /// One line of a finished subagent's settlement; a click goes to the child's session
    /// (`App::switch_to`), so `esc` comes back up to the parent as it does from `ctrl-s`. It is
    /// recorded over the notice row: the text stays the daemon's and `alt-n` still opens it.
    TaskAgent,
    /// One warning drawn as a card's line (`line_cards`); its one stop is the card's
    /// index in `note_cards`. A click opens the detail whole, in the same popup.
    NoteCard,
    /// The status row, when it left something out: a flash notice cut to its line, or a
    /// progress whose one-line form is not all of it. A click opens the whole of it.
    FlashNotice,
    /// A todo row's `waits on …` link (`todos_wait_links`), over the todos pane; its one stop
    /// is the link's index in that record. A click opens the job or the child the row waits on.
    TodoWait,
    /// A panel's title row in a plugin's pane - C3's *a click on a panel opens its view*. Its
    /// one stop is the panel's index in the view, and it is not a stop of the pane: a panel's
    /// title is a door, and Enter is for the rows behind it.
    PluginPanel,
    /// A member row of the `/rooms` roster column; its one stop is the row's index in
    /// `RoomsView::member_rows`. A click puts `@handle ` in the composer.
    RoomMember,
    /// A channel row of the `/rooms` list; its one stop is the row's index in
    /// `RoomsView::chan_rows`. A click enters the channel, as Enter in the switcher does.
    RoomChan,
    /// A row of the rooms sidebar; its one stop is the row's index in `Sidebar::rows`.
    SideRow,
    /// The sidebar's left border: a press on it starts a resize, a click does nothing.
    SideBorder,
    /// The editor column, whole: the pane's own mouse reports are rano's, and this is what a click
    /// on the frame around them means - the keyboard back in the editor.
    EditorColumn,
    /// The border between the editor and the conversation: a press on it starts a resize.
    EditorBorder,
    /// The decision card; its stops are the ladder's rows, and its reply box's rows as one more.
    Decision,
    /// The quit card; its stops are its two choices.
    QuitCard,
    /// The reseat card, open (`app::reseat`); its stops are its two choices.
    ReseatCard,
    /// The setting card (`/mode`, `/verbosity`, `/diff`, `/models`); its stops are its values.
    SettingCard,
    /// A count label on the composer's top edge.
    CountLabel(CountLabel),
    /// A picture's thumbnail rows in the conversation (`app::pictures`) - each row of the box,
    /// over the block the picture was drawn in. A click opens the picture larger, in the popup the
    /// change and the notice open in.
    Picture,
    /// A markdown card's rows in the conversation (`app::preview`): the header and the excerpt it
    /// drew. A click opens the document whole, in the popup the change and the picture open in.
    Document,
    /// A mermaid picture card's rows in the conversation (`app::mermaid`): the header and the
    /// picture. A click - or Enter over the newest - opens the raw mermaid source in the popup.
    Mermaid,
    /// A proposal card's rows in the conversation (`app::proposal`): a click - or Enter over the
    /// newest - puts the keyboard on the card.
    Proposal,
    /// A model or video card's rows in the conversation (`app::media`): the picture and its two
    /// status lines. A click - or Enter over the newest - opens the viewer popup.
    Media,
    /// The clause at the foot of a call's row saying the whole of its arguments are somewhere other than
    /// its header - a child's brief, a message sent to one. Its stop is the index in `items` of the call's
    /// OWN row, the number the clause was drawn from, and the door opens what the clause promised
    /// (`App::open_call_brief`). The header above it keeps the click it already had.
    CallArgs,
    /// One line of the open payload window; a click puts that line at the top of the window
    /// (`App::payload_click`), the same offset the arrows and the wheel move. The header and the
    /// seam are not this target: they are not lines of the payload.
    PayloadLine,
    /// The header's git field - its `(…)` on the header row; a click opens the repo card.
    GitField,
    /// The corner's repository: a click opens the merge queue pane scoped to that path
    /// (`QueueScope::Path`). It is the path and not the git field, which opens the card that can
    /// pin another repository; the rectangle is the span the header drew, never the path's length.
    HeaderRepo,
    /// The merge queue's standings on the composer's bottom edge, each word only while it has a
    /// count; a click opens the queue pane. The rectangle is read off the drawn row
    /// (`screen::drawn_span`) because the edge truncates from the right.
    QueueStandings,
    /// The `N stuck` word inside the standings: a click opens the pane on the stuck rows only.
    QueueStuck,
    /// One of the two shortcuts a pending switch draws on the status row, each a click that
    /// promotes the switch to its moment. The rectangle is the word's own cells, read off the drawn
    /// row, because the row truncates from the right.
    ModelWhen(ModelWhen),
    /// The compaction's `N chars written` on the status row: a click opens the summary turn's own
    /// text, tailing it as it arrives (`app::summary`). The rectangle is the counts' cells, read off
    /// the drawn row for `ModelWhen`'s reason, and there is none when the frame cut them.
    Written,
    /// The `waiting on: monitor …` words on the status row: a click opens the monitors view,
    /// the same door the box-top count and `/monitors` take. The rectangle is the drawn wait text's
    /// cells, read off the drawn row for `ModelWhen`'s reason, and there is none when the
    /// frame cut the words.
    WaitingMonitor,
    /// A link the frame drew (OSC 8), exactly the cells it covers, read off the finished row.
    /// The terminal cannot answer this one: the head takes the mouse, so the click is forwarded
    /// here and this program opens the URL itself.
    Link,
}

/// One target on the last frame: where it was, what it was, and which of its stops each
/// screen row belonged to - `(y, stop)`, in terminal rows, scroll applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    pub(crate) rect: Rect,
    pub(crate) target: Target,
    pub(crate) stops: Vec<(usize, usize)>,
}

impl Hit {
    /// The stop drawn on screen row `y`, if any.
    pub(crate) fn stop_at(&self, y: usize) -> Option<usize> {
        self.stops.iter().find(|(r, _)| *r == y).map(|(_, s)| *s)
    }
}

impl App {
    /// The topmost target under the pointer on the last frame, or nothing. Later records are
    /// on top: the queue's strip over the pane it sits in, a card over nothing.
    pub(crate) fn hit_at(&self, x: u16, y: u16) -> Option<&Hit> {
        let (x, y) = (usize::from(x), usize::from(y));
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
    }

    /// A pane's recorded stop rows, as screen rows - pane row `r` is on the screen at
    /// `top + r - pane_scroll` while it is inside the window. Read once, at draw time, with the
    /// scroll the draw itself clamped. A `/` filter's own line takes the body's first row, so every
    /// body row is one lower on the screen while it is up.
    fn pane_stops(&self, rows: &[usize], top: usize, room: usize) -> Vec<(usize, usize)> {
        let field = self.filter_rows();
        rows.iter()
            .enumerate()
            .filter_map(|(k, r)| {
                (field + r)
                    .checked_sub(self.pane_scroll)
                    .filter(|d| *d < room)
                    .map(|d| (top + d, k))
            })
            .collect()
    }

    /// The conversation's rectangle, recorded by `compose_screen` straight after `main_area`
    /// drew it, so the stops, the scroll and `drawn()` are this frame's. The whole terminal
    /// width, gutters included: a click in the margin beside a row is a click on that row.
    pub(crate) fn record_main_hits(
        &mut self,
        gutter: usize,
        term_w: usize,
        top: usize,
        room: usize,
    ) {
        self.hits.clear();
        self.link_targets.clear();
        self.plugin_legend_at.clear();
        let x = gutter;
        let rect = Rect {
            x: 0,
            y: top,
            w: term_w,
            h: room,
        };
        match self.drawn() {
            Drawn::Surface(s) => {
                let stops = match s {
                    Surface::Picker => self.picker_hits.clone(),
                    Surface::Todos => self.pane_stops(&self.todos_stop_rows, top, room),
                    Surface::Queue => self.pane_stops(&self.queue_stop_rows, top, room),
                    Surface::Subagents => self.pane_stops(&self.subagents_stop_rows, top, room),
                    Surface::Jobs => self.pane_stops(&self.jobs_stop_rows, top, room),
                    Surface::Monitors => self.pane_stops(&self.monitors_stop_rows, top, room),
                    Surface::Branch => self.pane_stops(&self.branch.stop_rows, top, room),
                    Surface::PluginPane => self.pane_stops(&self.plugin_stop_rows, top, room),
                    Surface::Standing => self.pane_stops(&self.standing_stop_rows, top, room),
                    Surface::Config => self.pane_stops(&self.config_stop_rows(), top, room),
                    // Both rows of a listed pane are its stop: the title and its `/pane NAME`.
                    Surface::Listing => self
                        .pane_listing_rows
                        .iter()
                        .enumerate()
                        .flat_map(|(k, r)| r.clone().map(move |row| (row, k)))
                        .filter_map(|(row, k)| {
                            (self.filter_rows() + row)
                                .checked_sub(self.pane_scroll)
                                .filter(|d| *d < room)
                                .map(|d| (top + d, k))
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                self.hits.push(Hit {
                    rect,
                    target: Target::Surface(s),
                    stops,
                });
                // Each `waits on …` link, over the row it sits on - exactly the columns its
                // words were drawn in, and only while the window shows its row.
                if s == Surface::Todos {
                    for (k, l) in self.todos_wait_links.clone().into_iter().enumerate() {
                        if let Some(d) = l.row.checked_sub(self.pane_scroll)
                            && d < room
                        {
                            self.hits.push(Hit {
                                rect: Rect {
                                    x: x + l.from,
                                    y: top + d,
                                    w: l.to.saturating_sub(l.from),
                                    h: 1,
                                },
                                target: Target::TodoWait,
                                stops: vec![(top + d, k)],
                            });
                        }
                    }
                }
                // The channel list's rows, exactly where the draw put them.
                if s == Surface::Rooms {
                    let w = self.rooms_left_w;
                    for (k, (row, kind)) in self.rooms.chan_rows.clone().into_iter().enumerate() {
                        let (hx, hw) = match kind {
                            crate::app::rooms::ListRow::Mute(_) => (x + w.saturating_sub(3), 3),
                            _ => (x, w),
                        };
                        self.hits.push(Hit {
                            rect: Rect {
                                x: hx,
                                y: top + row,
                                w: hw,
                                h: 1,
                            },
                            target: Target::RoomChan,
                            stops: vec![(top + row, k)],
                        });
                    }
                }
                // The roster column's member rows, exactly where the draw put them.
                if s == Surface::Rooms {
                    let (col, w) = self.rooms.member_col;
                    for (k, (row, _)) in self.rooms.member_rows.clone().into_iter().enumerate() {
                        if row < room {
                            self.hits.push(Hit {
                                rect: Rect {
                                    x: x + col,
                                    y: top + row,
                                    w,
                                    h: 1,
                                },
                                target: Target::RoomMember,
                                stops: vec![(top + row, k)],
                            });
                        }
                    }
                }
                // A plugin pane's panels, over the title rows they were drawn on, scroll applied.
                // A title scrolled out of the window is not a target, so a click lands on the
                // panel whose title the operator saw.
                if s == Surface::PluginPane {
                    for (row, panel) in self.plugin_panel_rows.clone() {
                        if let Some(d) = row.checked_sub(self.pane_scroll)
                            && d < room
                        {
                            self.hits.push(Hit {
                                rect: Rect {
                                    x,
                                    y: top + d,
                                    w: term_w.saturating_sub(x),
                                    h: 1,
                                },
                                target: Target::PluginPanel,
                                stops: vec![(top + d, panel)],
                            });
                        }
                    }
                    // The rows a legend documents, in terminal rows: a hover reads this to answer
                    // what a label means. Not a hit - a legend row is documentation and a click on
                    // it acts on nothing. The translation lives here, with the top and the scroll.
                    self.plugin_legend_at = self
                        .plugin_legend_rows
                        .iter()
                        .filter_map(|(row, key)| {
                            row.checked_sub(self.pane_scroll)
                                .filter(|d| *d < room)
                                .map(|d| (top + d, key.clone()))
                        })
                        .collect();
                    // The counted seams, the same way: not stops, so a click on one is nobody's.
                    self.plugin_seam_at = self
                        .plugin_seam_rows
                        .iter()
                        .filter_map(|row| {
                            row.checked_sub(self.pane_scroll)
                                .filter(|d| *d < room)
                                .map(|d| top + d)
                        })
                        .collect();
                }
            }
            Drawn::Conversation => {
                let stops = self
                    .file_rows
                    .iter()
                    .enumerate()
                    .map(|(k, (row, _))| (*row, k))
                    .collect();
                self.hits.push(Hit {
                    rect,
                    target: Target::Conversation,
                    stops,
                });
                // The clause that opens a call's whole text - one rectangle on its own row, whole width, like
                // the notice rows and the markdown cards, whose rows `compose_screen` has already shifted to
                // the terminal's. Recorded before the payload window's lines on purpose: while a window is open
                // on this row its lines answer, which is what the reader is looking at.
                for (r, k) in self.brief_rows.iter().copied() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y: r,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::CallArgs,
                        stops: vec![(r, k)],
                    });
                }
                // The open window's lines, over the conversation they are drawn in: one rectangle
                // a row, whole width. Recorded before the notices and cards, so a line of the
                // window is the conversation's own and anything drawn over it keeps it.
                for (r, line) in self.payload_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y: top + r,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::PayloadLine,
                        stops: vec![(top + r, line)],
                    });
                }
                // The notice rows, over the conversation they sit in - one rectangle a row,
                // the whole width, like the conversation's own: later records are on top.
                for (y, k) in self.notice_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::Notice,
                        stops: vec![(y, k)],
                    });
                }
                // A finished child's line, over the notice it is - recorded after it, so it
                // is the target a click on that row finds: the line is a door to the child, and
                // the popup behind it is the secondary reading (`alt-n`).
                for (y, k) in self.task_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::TaskAgent,
                        stops: vec![(y, k)],
                    });
                }
                for (y, i) in self.card_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::NoteCard,
                        stops: vec![(y, i)],
                    });
                }
                // A picture's rows, over the block it was drawn in - one rectangle a row, the
                // whole width, like a notice's: the thumbnail is a box of placeholder cells whose
                // columns a person cannot see, so the row IS the target.
                for (y, k) in self.picture_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::Picture,
                        stops: vec![(y, k)],
                    });
                }
                // A markdown card's rows, over the block they were drawn in - one rectangle a row,
                // like a picture's, because the whole card is the door and not a word in it.
                for (y, k) in self.document_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::Document,
                        stops: vec![(y, k)],
                    });
                }
                // A mermaid card's rows, the same way: the whole card opens the raw source.
                for (y, k) in self.mermaid_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::Mermaid,
                        stops: vec![(y, k)],
                    });
                }
                // A proposal card's rows: the whole card takes the keyboard.
                for (y, k) in self.proposal_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::Proposal,
                        stops: vec![(y, k)],
                    });
                }
                // A model or video card's rows: the whole card opens its viewer.
                for (y, k) in self.media_rows.clone() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::Media,
                        stops: vec![(y, k)],
                    });
                }
                // The turn's own call cards, over the rows they were drawn in: the live pane is
                // the conversation's too. Pushed after the conversation's rectangle, so a click on
                // a card is the card's.
                for (k, (y, _)) in self.call_rows.clone().into_iter().enumerate() {
                    self.hits.push(Hit {
                        rect: Rect {
                            x: 0,
                            y,
                            w: term_w,
                            h: 1,
                        },
                        target: Target::LiveCall,
                        stops: vec![(y, k)],
                    });
                }
            }
            // rano takes its own mouse reports before `App::key` (`App::route`), a `!term` pane
            // is handed none, and the diff popup owns every key while it is up.
            Drawn::Term | Drawn::DiffPopup | Drawn::Editor => {}
        }
    }

    /// A card in the chrome, recorded where the frame put it: `top` is its first screen row,
    /// `stops` its rows relative to that. Rows past the frame are dropped.
    pub(crate) fn record_card_hit(
        &mut self,
        target: Target,
        rect: Rect,
        stops: impl IntoIterator<Item = (usize, usize)>,
        h: usize,
    ) {
        let stops: Vec<(usize, usize)> = stops.into_iter().filter(|(y, _)| *y < h).collect();
        let rect = Rect {
            h: rect.h.min(h.saturating_sub(rect.y)),
            ..rect
        };
        if rect.h > 0 {
            self.hits.push(Hit {
                rect,
                target,
                stops,
            });
        }
    }
}
