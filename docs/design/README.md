# Design notes

One note per feature area. A note says what was decided and why, what was
built, and what was checked. Older notes are prose; new ones, and old ones
when they are next touched, follow the shape below.

## Shape of a note

1. **Status.** One line: proposed, built, or built in part, with the date.
2. **Problem.** What a person could not do, or what went wrong.
3. **Non-goals.** What this deliberately does not do, so nobody has to
   guess whether an omission is a gap.
4. **Invariants.** A numbered list of statements about behaviour that must
   stay true, each one checkable: "A person's lease never lapses", not
   "leases are handled safely". No implementation detail. The numbers are
   stable: a dropped invariant keeps its number and says "dropped".
5. **Design.** How it works, in as much detail as the next reader needs.
6. **Checks.** A table with one row per invariant:

   | # | Check | How | Verified |
   | --- | --- | --- | --- |
   | 1 | the test or the manual step | `test`, `manual` or `none` | date, or "no" |

   "Verified" is the date the check last passed, or "no" with the reason.
   An invariant with no check is still listed, with "none": the table is
   there to make the gaps visible, not to look complete.
7. **Open.** What is left, and what would decide it.

Code references name a file and an item (`router.rs`, `set_hook_note`), not
a line number.

The first note in this shape is `warp-lessons.md`.
