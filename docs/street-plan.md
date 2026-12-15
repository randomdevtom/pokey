# Plan: a street of any length

Agreed with the user on 2026-12-15 (grilled, answers final). Built on
2026-12-15 (protocol 12): steps 1-8 below are done, as described in
"What was built". Not yet tried on two real PCs.

## What was built

- Config: `Friend.edge` is now the side of my street (left or right
  only), `Friend.place` how many doors out. `Config::place` moves a
  friend, `tidy_street` moves old top/bottom seats onto the street.
- Messages go to a `Peer` (from the friend's endpoint id), not an edge.
- Walking: the host sends `Message::Onward { along }` when the visitor
  leaves its side opposite the one they came in by; the visitor's guest
  goes on to the next friend in *its* street (`visit::guest::Way`) and
  sends `Enter { along, side }` with the side facing it. The host relay
  is gone.
- `Command::Visit(id)`: the guest arms that friend's side for one
  crossing (`GuestEvent::Jump`) and `visit::go_in` pushes the pointer.
- Street UI: doors in my order, `+` at both ends (menu: off-street
  friends, Pair someone new), click a door to go in, right-click for
  the card (Take off the street), drag a door to move it.
- Parties: half the circle on each side for the street; walking uses the
  whole circle either way, so it goes round.

## The design

1. My street is a row of my own paired friends, in my order, me in the
   middle: some to my left, some to my right. A friend can also be paired
   but off the street (friends list only).
2. One door per friend. No limit on how long the street is.
3. Walking: my left/right screen edges lead to the friends next to me.
   From their screen I keep walking to the next friend in **my** order,
   whatever their own street says (John's street being Ana, Bia doesn't
   matter: past John I reach Kevin, then Steve).
4. I come in on the side facing me on my street: Kevin is to my right, so
   I enter his left edge.
5. Clicking any door, near or far, jumps me straight onto that friend's
   screen (their door must be open, as now).
6. The `+` doorway at each end opens a menu: my friends not on the street,
   plus "Pair someone new".
7. Drag a door along the street to move it. Click a door, "Take off the
   street" on their card to remove it.
8. Top and bottom edges go away; friends sitting there move onto the
   street.
9. Parties: a shared circle in the host's order while in one (as today:
   past the last person wraps to the first). My own street comes back
   when I leave.

Defaults I picked (user didn't object yet): current left/right neighbors
become the doors next to me; walking past the last door does nothing.

## How it works today (what must change)

- `config::Friend.edge: Option<Edge>` is the seat. At most one friend per
  edge; Top/Bottom exist.
- Messages are addressed by **edge** everywhere: `Outbox` carries
  `(Edge, Message)`, `Target.to`, `HostWatches`, the guest, the lender,
  files. `app.rs` maps edge to the neighbor's link.
- Far doors (`ui::far_doors`) come from my neighbors' rows (their
  streets), and walking past a neighbor is a **relay**: the neighbor's
  host forwards me to its own neighbor (`host.rs` `Relay`,
  `Message::Relayed`, `relaying` watch).

## Steps

1. **Config.** Replace `Friend.edge` with a street: `Config.street:
   Vec<StreetSpot>` (`left: Vec<EndpointId>` nearest first, `right:
   Vec<EndpointId>` nearest first), or `Friend.place: Option<i32>`
   (negative left, positive right, 0 unused). Migration on load: edge
   Left -> -1, Right -> 1, Top -> next free left, Bottom -> next free
   right. Keep reading old configs; write the new field.
2. **Address by friend, not edge.** Change `Outbox` to `(EndpointId,
   Message)` (or a small `Peer` id). Edges stay only for geometry: which
   screen edge leads where = the friend at -1 / +1. Touch: protocol.rs
   Outbox, app.rs routing, host.rs, guest.rs, bubble.rs `Target.to`,
   lend.rs `Lent.to`, files.rs. Big but mechanical; do it first, with
   tests green, before any behavior change.
3. **Walking past a friend, guest-driven.** When I'm on John's screen and
   reach his far edge (the one pointing away from me in my order), John's
   host tells me `Message::ReachedEdge(edge)` instead of relaying. My guest
   then leaves John and enters the next friend in my order (Kevin)
   directly, on the edge facing me (Kevin to my right: his left edge),
   along the same height. Needs: the guest knows my street order
   (pass it in like the edges now). Drop `Relay` / `Relayed` /
   `relaying` once the party circle also works this way.
4. **Jump to any door.** `Command::GoIn` today warps to my own edge; add
   `Command::Visit(friend_id)`: the guest opens a visit straight to that
   friend, entering at the side facing me (or the middle if off-street /
   in a party). Reuse the "Go to their screen" path (`visit::go_in`).
5. **Street UI** (`ui/street.rs`, `ui/mod.rs`): draw `left` and `right`
   lists around me (replace `far_left`/`far_right` built from neighbors'
   rows; those rows and `Person`'s neighbor lists can go). `+` at both
   ends: popup menu with off-street friends + "Pair someone new"
   (pairing with `edge: None`, then place). Drag a door to reorder
   (street.rs already has press/drag state for panning: a press on a door
   that moves becomes a door drag; drop index decides the new spot).
   Card: "Take off the street". Friends tab "Sits:" buttons become
   "On the street / Off".
6. **Parties:** members' circle order replaces my street while in a party
   (left = previous member, right = next, walking wraps). Same
   guest-driven walking as step 3.
7. **Protocol version bump** (both PCs must update). README: street,
   doors, walking, clicking doors.
8. Tests: config migration; walking order follows my street not theirs
   (tests/visit.rs or tests/link.rs harness with 3-4 fake peers); jump to
   a far door; party circle wrap.

## Unfinished work lying around (same session)

- Short party invite codes (`7-guitar-ocean`, one per person, carrying
  the long code over magic-wormhole): `pairing::invite/redeem`,
  `Command::InviteToParty/CancelInvite`, party UI with "Invite someone"
  and "Copy long code" (fixes the squashed "Copy code" button). Built,
  committed with this plan, not tested with two PCs.
- Branch `windows-lend`: lending windows from Windows. CI green on
  Windows/Linux; merge into main after macOS passes.
- Release 0.13.0 not tagged yet (video speedup, Sway, tray, drag-to-lend,
  gun shop, steal, presence). Tag after macOS CI on main passes.
