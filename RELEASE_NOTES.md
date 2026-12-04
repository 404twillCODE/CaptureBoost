## What's new in 0.3.9

- **Smooth pacing** (new switch under Frame generation, on by default): evens out micro stutter caused by frames arriving unevenly. It adds about 17 ms of delay; turn it off if you want the lowest delay.
- The 30 fps filter now takes a new picture at once after one that was held too long.
- The log now says when stutter comes from the AI or the window being late.
