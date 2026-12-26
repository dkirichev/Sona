// Unlock-to-answer, the part that needs a screen (internal/CALL_PLAN.md §3.3, A-19).
//
// Answering from the lock screen costs a check that the person holding the phone is the
// owner. The OS does that check itself wherever it can — a fingerprint, or the device
// PIN/pattern/password, driven from Rust with no UI of ours involved. This file covers the
// one case the OS cannot: a phone with no enrolled factor at all, where Sona's own
// password or unlock PIN is the only thing left to ask for. Never a silent pass.
// A-19 — an answer taken over the OS keyguard, on a phone whose own lock screen can vouch
// for nobody (no fingerprint enrolled, no device PIN/pattern/password): the OS has nothing
// to ask, so Sona asks for its own password or unlock PIN instead. Never a silent pass —
// the backend sends no answer claim until this succeeds, and the attempt times out by
// itself if it never does.
let answerQuestion = null; // a field of the dialog, which says whether it is still that one
const answerQuestionOpen = () =>
  !!answerQuestion && answerQuestion.isConnected && !$('#modal').hidden;
async function promptAnswerCredential() {
  if (answerQuestionOpen()) return; // the event and the resync can both arrive
  try {
    if (!sec) await refreshSec();
    if (answerQuestionOpen()) return;
    const asked = unlockAuthPrompt('Unlock to answer',
      'This phone has no fingerprint or screen lock for Sona to check, so it asks here.');
    answerQuestion = $('#mo-no');
    // Over the ring, which is still up: under it nobody saw the question, only a ring again.
    $('#modal').classList.add('oncall');
    const auth = await asked;
    if (!auth) return; // cancelled: the call's own deadline ends the attempt
    await invoke('answer_with_app_credential',
      { password: auth.password || null, pin: auth.pin || null });
  } catch (e) {
    toast(say(e), 'err');
  }
}
// The call is over: there is nothing left to unlock, and the next one is not to find this in
// front of it.
function dropAnswerQuestion() {
  if (answerQuestionOpen()) answerQuestion.click(); // its Cancel
}
