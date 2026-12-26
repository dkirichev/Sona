// ═══════════════════════════════════════════════════════════════════════════════
// Another call of the same group, with people in it, while we are in this one: two that both
// had somebody before either heard of the other. Nobody is taken out of a call they talk in:
// the call's screen says so, and offers to go over (src-tauri/src/call/group_other.rs).
// ═══════════════════════════════════════════════════════════════════════════════

// `people`: who is over there (nobody: no such call, or not any more).
function paintOtherCall(people) {
  const el = $('#call-other');
  const there = callUi.group && callUi.mode === 'connected' && Array.isArray(people) ? people : [];
  const shown = !el.hidden;
  if (there.length) {
    const few = there.length > 3 ? [...there.slice(0, 2), `${there.length - 2} others`] : there;
    const names = few.slice(0, -1).join(', ') + ' and ' + few[few.length - 1];
    setText($('#call-other-who'), `Another call of this group is running, with ${names}`);
  }
  el.hidden = !there.length;
  if (shown !== !el.hidden && callUi.mode) layoutStage(false);
}

$('#call-other-join').onclick = async () => {
  const b = $('#call-other-join');
  if (b.disabled) return;
  busy(b, true, 'Joining…');
  try { await invoke('group_call_switch', { groupId: folk.groupId }); }
  // Still in this call, or out of it (`moving` came) and not in the other.
  catch (e) { if (callUi.mode === 'connected') toast(say(e), 'err'); else startFailed(e); }
  busy(b, false);
};

// The shell has left our call and is on its way into the other.
function groupMoving(p) {
  if (!callUi.group || !callUi.mode) return;
  hideCall();
  callUi.group = true;
  peopleStarting(p.group_id, false);
  groupJoining(p.name);
}
