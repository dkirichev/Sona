// ═══════════════════════════════════════════════════════════════════════════════
// The running call's time: from when it counts, and how it is written.
// ═══════════════════════════════════════════════════════════════════════════════

// How long the running call has been connected is the app's to say (`connected_ms` in what
// `call_status` has of it), not this page's: a call answered from the notification is up before
// anybody opens the app, and a hidden page may hear of the connection only as it is shown.
function callAge(st) {
  if (!st || typeof st.connected_ms !== 'number') return;
  const since = Date.now() - st.connected_ms;
  callUi.sinceHint = since; // for a timer that has yet to start
  // (A second's play: the answer took a moment, and a clock must not jitter.)
  if (callUi.timer && Math.abs(since - callUi.startedAt) > 1000) callUi.startedAt = since;
}
document.addEventListener('visibilitychange', async () => {
  if (document.visibilityState === 'hidden' || !callUi.mode) return;
  try {
    const st = await invoke('call_status');
    if (callUi.mode) callAge(st.active || st.reconnecting || st.group_active);
  } catch (_) {}
});

// The running call's length as its history chip will say it: m:ss, and h:mm:ss from an hour.
function callLength(s) {
  s = Math.max(0, s | 0);
  if (s < 3600) return mss(s);
  const m = Math.floor(s / 60) % 60;
  return Math.floor(s / 3600) + ':' + String(m).padStart(2, '0') + ':' + String(s % 60).padStart(2, '0');
}
