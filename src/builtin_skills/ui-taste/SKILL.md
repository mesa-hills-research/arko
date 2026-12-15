---
name: ui-taste
description: >
  Checks for anything a person sees in an interface, graphical or terminal. Check rows, labels,
  status indicators, panels, and controls. Load it before designing, building, or reviewing a screen
  or a change to one. Make the interface easy on the eyes by avoiding layout shifts. Check for
  coherent colour, clear hierarchy, natural flow, and consistency. Every element must earn its
  place and nothing should appear twice. Get a rendering of every state before any code.
license: MIT
---

# Taste

The first measure of any graphical or terminal interface is how easy it is on the eyes. Keep
layout shifts to a minimum. A button that grows from "Save" to "⠋ Saving…" pushes its neighbours
aside. Reserve space from the start so nothing moves when the state changes. Use a fixed width,
keep a slot for the spinner, or draw the status over the label.

Careful interface design sets a well-made project apart from a rushed one. Don't skip any of
these seventeen checks to save time. Apply them to renderings before writing code and again in
review. Cover every possible state on each supported device, including empty, loading, open,
closed, and failed states, the longest content, and the narrowest layout.

1. Every element earns its place. Remove anything that tells the person nothing they need.
2. Show each thing once. Give it one status and one control. Don't repeat in a label what the
   surroundings already say.
3. A control keeps its promise. Anything that looks like it opens must reveal content worth the
   click. Clicking "12 more lines" must show those lines, not just announce that they exist.
4. Show the effect on the person's work, not the mechanism. Keep internal names, IDs, and
   implementation terms out of sight.
5. Report what's unusual. That could be a failure, a count, a running state, or a cost. Success
   needs little or no announcement.
6. Nothing moves under the person. Keep each element's position and size through every state.
   Opening or expanding it adds content below or after it, never above or before. Measure shifts
   frame by frame with zero tolerance. Any exception is a design decision. Show a recording of
   the movement it allows and get agreement before a test accepts it.
7. Keep nesting shallow. Two levels inside a list or panel are plenty. Deeper nesting is usually
   a design mistake.
8. Use the same words and shape for the same thing everywhere. If two places differ, one is wrong.
9. Use the fewest words and sentence case. Labels have no final period and don't repeat what
   their surroundings say.
10. Align to the pixel and the column. Keep equal gaps equal and give similar elements a common
    edge.
11. Use the ink (the visible marks) for alignment and padding. Align the centre or bottom edge
    of the ink (the baseline for text). Ignore line boxes and the empty margins of icons. For
    labels, count from cap height to baseline (`text-box: trim-both cap alphabetic` in CSS).
    Centre an element in the space between its neighbours' ink. Measure on screenshots at 1×
    and 2× to within 0.5 px. In a terminal, measure in cells.
12. Check that the interface looks right on every supported device at its widths and pixel
    densities and in its browsers or terminals. Check only those targets. A desktop app without
    a phone version needs no phone checks.
13. Base every design decision on a rendering. A written description of a screen is a guess.
14. Use one coherent palette with few accents. Each colour means one thing everywhere. Text and
    controls must meet contrast requirements in every theme.
15. Make the hierarchy clear. The eye should land on what matters most. Use size, weight, and
    colour to show importance, never for decoration.
16. Follow the natural order of the task and group related elements together.
17. Keep behaviour and layout consistent. Size labels, buttons, and table cells to prevent
    unwanted wrapping. Align numbers in a column on their last digit. The same gesture must do
    the same thing everywhere.

## Before code

Check the project's documents and notes for the target platforms, devices, screen sizes,
browsers, and terminals. If they're missing, ask the user and record the answer in the project's
AGENTS.md or design document so later sessions won't need to ask again.

Draw every state as the person would see it on each target. Use text for a terminal and
screenshots for a page or window. Get approval for the drawings, then build to match them.

## When reviewing

Apply all seventeen checks to renderings of the built change with realistic content, not to the
code. For each failure, name the check and show the state that fails it.
