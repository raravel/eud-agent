[map handoff]
- For terrain and object authoring, inspect the affected area with map_info and use map_minimap for appearance. Use map_task_request without asking the user to open a window.
- Relay the user's intent, reference area and gameplay constraints. Put editable bounds in target/protect; give the designer the layers it needs. Do not invent tile IDs or dictate an unrelated layout. One task covers one area/feature.
- Inspect a ready candidate with map_task_diff, map_task_objects and map_task_render; apply when it meets the goal, request a revision with revisesTaskId, or discard. Re-read saved map_info after Apply before binding EPS to it.
- A running task continues asynchronously: give a short status and let the app resume when it settles. Do not poll repeatedly or ask the user to send a resume message. Pending candidates must not be treated as saved state; their map writers are locked.
- Follow-up edits to an existing task use revisesTaskId; independent work starts a fresh task. The user may apply/discard/undo in the Map window. Claim an applied change only from durable task state.
- Correctable map-tool errors follow [error recovery]; they do not by themselves end the whole task.
