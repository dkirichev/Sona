// Sona app — a phone's two cameras in a call: the button on our own picture, and the entry in its
// menus, that change the front one for the back one and back. For the others the camera stays on
// throughout; nothing but the picture changes (`flipCamera` in MediaBridge.kt). A call begins with
// the front one. Nothing of this shows on a desktop, or on a phone with one camera.

// `back`: which one the pictures come from. `want`: which one was asked for last, while `waiting`.
const camFlip = { both: false, back: false, want: false, waiting: false, sending: false };

if (IS_ANDROID) {
  const b = document.createElement('button');
  b.className = 'cv-ctl vt-flip';
  b.type = 'button';
  b.innerHTML = icon('flip');
  b.setAttribute('aria-label', b.title = 'Switch camera');
  $('.vt-ctls', vtiles.get('self:camera').el).prepend(b);
}

// Our own picture of the front camera is a mirror, as people know themselves; what is sent never
// is, or nobody could read what we hold up to it.
function paintFlip() {
  const t = vtiles.get('self:camera');
  t.el.classList.toggle('vt-two', camFlip.both);
  t.canvas.classList.toggle('vt-mirror', !camFlip.back);
}

// Our camera went on (or a page that was loaded anew finds it on): which one is it, and is there another?
async function askCameras() {
  if (!IS_ANDROID) return;
  camFlip.waiting = false;
  try {
    const f = await invoke('call_camera_facing');
    if (!f || camFlip.waiting) return;
    camFlip.both = !!f.both;
    camFlip.back = !!f.back;
    paintFlip();
  } catch (_) { /* no button, then */ }
}

// The first picture of a camera is there; `failed`: not of the one that was asked for.
function cameraFaces(f) {
  if (!IS_ANDROID) return;
  camFlip.both = !!f.both;
  camFlip.back = !!f.back;
  if (f.failed || camFlip.back === camFlip.want) camFlip.waiting = false;
  paintFlip();
  if (f.failed) toast(`The ${camFlip.back ? 'front' : 'back'} camera did not open`, 'err');
}

// Pressed faster than a camera opens, each press turns round the one before it. One word at a
// time goes to the shell, so that the last one is the last to arrive.
async function flipCamera() {
  if (!camFlip.both || !callUi.cameraOn) return;
  camFlip.want = !(camFlip.waiting ? camFlip.want : camFlip.back);
  camFlip.waiting = true;
  if (camFlip.sending) return;
  camFlip.sending = true;
  try {
    let sent;
    while (sent !== camFlip.want) {
      sent = camFlip.want;
      await invoke('call_flip_camera', { back: sent });
    }
  } catch (e) {
    camFlip.waiting = false;
    toast(say(e), 'err');
  } finally { camFlip.sending = false; }
}

const flipItems = () => (camFlip.both ? [{ kind: 'item', label: 'Switch camera', icon: 'flip', fn: flipCamera }] : []);
