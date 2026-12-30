---
name: olo-tasks
description: Keep this Rex session's shared task board with `olo task`. Use at the start of any work of three steps or more, when the person asks for a plan, tasks or a to-do list, when a step needs their sign-off or supervision, and when you are given a task ID such as 3.2. The person sees the board beside your terminal. Only when `REX_BLOCK` is set.
---

# The session's task board

Each Rex session has one board of tasks. Every agent in the session's
tabs reads and changes it with `olo task`, and the person sees it in a
sidebar of Olo Rex Client, where they tick, add, edit and remove tasks
too. Other sessions can't see it. It goes when the session closes, so
write anything that must last into the repository.

    olo task list
    olo task add "Task board" --step "Brainstorm" --step "Write spec" \
      --sign-off-step "Review spec" --step "Development" --supervise-step "Deploy"
    olo task start 1.1
    olo task done 1.1
    olo task ask 1.3 --note "Spec: docs/spec.md. Please check the lifetime rules."
    olo task wait 1.3

`olo task --help` has every command. `list` and `next` take `--json`.

## Keeping the board

- Run `olo task list` when you start work in a session. The person or
  another agent may already have put your work there.
- Use the board for work of three steps or more, or when the person asks
  for tasks. Leave smaller work off it.
- Make one task for each feature, with its stages as steps. Steps have no
  steps of their own. Keep small details in your own to-do list.
- Run `olo task start ID` when you begin a step, which shows the person
  your tab on it, and `olo task done ID` once you have verified the step.
  A task is done when its last step is.
- A step you started is yours until you finish it, your tab closes or you
  exit. Then it is free for others. If you are started again, run `olo task
  start ID` again for the step you go on with.
- Leave steps alone that another tab has claimed. `done`, `edit`, `mark`,
  `reopen` and `remove` are refused there, except on steps of agents you
  started with `olo agent`. Add `--take` only when you know that nobody
  works on the step any more, or when the person tells you to.
- What the person wrote is for you to start and finish. Only they can
  rename or remove it.
- When you give work to a subagent, give it the ID of its step. It starts
  and finishes that step and makes no second plan.
- The person may change the board at any time. Read it again before you
  start the next step.

## Steps that need the person

Two marks say how a step involves the person:

- **Sign-off** (`--sign-off-step`, `--sign-off`): the person decides. Only
  they can tick it.
- **Supervise** (`--supervise-step`, `--supervise`): the person wants to
  watch, because a mistake would be costly, as in a deploy or a migration.
  You tick it yourself.

When the work for a sign-off is ready, run `olo task ask ID` with a note
that says what to look at and where it is. The person gets a notification
with it. Then run `olo task wait ID`, in the background if your harness
tells you when a background command ends, and in the foreground otherwise.
Do no work that depends on the answer until `wait` returns:

| Status | What happened | What to do |
|---|---|---|
| 0 | The person approved the step | Go on |
| 4 | They sent it back; their note is printed | Change what it says, then `ask` and `wait` again |
| 5 | The step or its sign-off mark was removed | Read the board again |
| 124 | The time given with `--timeout` passed | Wait again |

A command that is refused exits with 1 and says why. Don't look for a way
round it: tell the person if it stops your work. Status 69 means that this
host has no service that keeps tasks yet. Go on without the board.
