'use strict';
// 远控声音（标题栏两个图标）：
//   喇叭：远端电脑的系统声音。开关记在 localStorage（sd_spk），关掉时也通知被控端停止采集，省流量
//   麦克风：把本机麦克风的声音发给远端，由远端电脑的默认扬声器放出来。默认关，不记忆
// 被控端在 SDP 里给了一条双向的声音轨：它往这边发系统声音，这边可以在同一条轨上回发麦克风，
// 开关麦克风只是换掉发送的轨（replaceTrack），不用重新协商
// eslint-disable-next-line no-unused-vars
function sdAudio({ video, send, toast, view, preview, extend }) {
  const spkBtn = document.getElementById('r-spk');
  const micBtn = document.getElementById('r-mic');
  const SPK = '<path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z"/>';
  const ICON = {
    spk: `<svg viewBox="0 0 24 24">${SPK}<path d="M15.5 9a4 4 0 0 1 0 6M18 6.5a7.5 7.5 0 0 1 0 11"/></svg>`,
    spkOff: `<svg viewBox="0 0 24 24">${SPK}<path d="M16 9.5l5 5M21 9.5l-5 5"/></svg>`,
    mic: '<svg viewBox="0 0 24 24"><rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M8.5 21h7"/></svg>',
    micOff: '<svg viewBox="0 0 24 24"><rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M8.5 21h7M4 4l16 16"/></svg>',
  };
  let spkOn = !extend;
  if (!extend) {
    try { spkOn = localStorage.getItem('sd_spk') !== '0'; } catch {}
  }
  let pc = null, mic = null, waiting = false;

  function render() {
    spkBtn.innerHTML = spkOn ? ICON.spk : ICON.spkOff;
    spkBtn.title = spkOn ? '远端声音：开（点击关闭）' : '远端声音：关（点击打开）';
    spkBtn.classList.toggle('off', !spkOn);
    micBtn.innerHTML = mic ? ICON.mic : ICON.micOff;
    micBtn.title = mic ? '麦克风：开，对方能听到你（点击关闭）' : '麦克风：关（点击打开，把你的声音放给对方）';
    micBtn.classList.toggle('live', !!mic);
  }

  // 浏览器的自动播放规则：页面还没被点过时，带声音的媒体不让自动播放（强行取消静音会让画面也停住）。
  // 所以画面总是先静音播放，等用户第一次点按 / 按键时再打开声音
  function unwait() {
    document.removeEventListener('pointerdown', onGesture, true);
    document.removeEventListener('keydown', onGesture, true);
    waiting = false;
  }
  function wait() {
    if (waiting) return;
    waiting = true;
    document.addEventListener('pointerdown', onGesture, true);
    document.addEventListener('keydown', onGesture, true);
  }
  function onGesture() {
    unwait();
    applyMute();
  }
  function applyMute() {
    if (preview || !spkOn) { video.muted = true; return; }
    const active = !navigator.userActivation || navigator.userActivation.hasBeenActive;
    if (!active) {
      video.muted = true;
      wait();
      return;
    }
    video.muted = false;
    // 万一还是被拦了（画面被暂停）：退回静音，继续等用户操作
    if (video.srcObject) video.play().catch(() => { video.muted = true; video.play().catch(() => {}); wait(); });
  }

  const audioTransceiver = () => pc && pc.getTransceivers().find((t) => t.receiver && t.receiver.track && t.receiver.track.kind === 'audio');

  function stopMic() {
    if (!mic) return;
    mic.getTracks().forEach((t) => t.stop());
    mic = null;
    const tr = audioTransceiver();
    if (tr && pc && pc.connectionState !== 'closed') tr.sender.replaceTrack(null).catch(() => {});
    render();
  }

  async function startMic() {
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) return toast('这个页面用不了麦克风（需要 https 访问）', 4000);
    const tr = audioTransceiver();
    if (!tr || !/send/.test(tr.currentDirection || tr.direction)) return toast('对方的客户端版本不支持接收麦克风声音', 4000);
    let s;
    try {
      s = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
    } catch (e) {
      return toast('打不开麦克风：' + (e && e.name === 'NotAllowedError' ? '没有麦克风权限' : (e && e.message) || e), 4000);
    }
    if (!pc || audioTransceiver() !== tr) { s.getTracks().forEach((t) => t.stop()); return; }
    try {
      await tr.sender.replaceTrack(s.getAudioTracks()[0]);
    } catch (e) {
      s.getTracks().forEach((t) => t.stop());
      return toast('发送麦克风声音失败：' + e, 4000);
    }
    mic = s;
    render();
    toast('麦克风已打开：对方电脑会放出你的声音');
  }

  spkBtn.onclick = () => {
    spkOn = !spkOn;
    try { localStorage.setItem('sd_spk', spkOn ? '1' : '0'); } catch {}
    send({ t: 'audio', on: spkOn });
    applyMute();
    render();
  };
  micBtn.onclick = () => (mic ? stopMic() : startMic());
  render();

  return {
    // 新会话开始
    begin(p) {
      pc = p;
      spkBtn.hidden = micBtn.hidden = true;
      video.muted = true;
    },
    // 收到远端的轨：有声音轨才显示两个按钮（老版本被控端没有声音轨）
    track(e) {
      if (e.track.kind !== 'audio' || preview) return;
      spkBtn.hidden = false;
      micBtn.hidden = !!view;
    },
    // 画面开始播放之后再按设置决定要不要出声
    playing() { applyMute(); },
    // 数据通道连上：告诉被控端要不要采声音
    open() { send({ t: 'audio', on: spkOn && !preview }); },
    // 应答之前：把声音轨设成双向，之后才能不重新协商就把麦克风换上去
    beforeAnswer() {
      const tr = audioTransceiver();
      if (tr && !view && !preview) { try { tr.direction = 'sendrecv'; } catch {} }
    },
    // 浏览器默认按单声道解 Opus，要在自己的应答里声明 stereo=1 才会按立体声解
    munge(sdp) {
      const m = /a=rtpmap:(\d+) opus\/48000\/2/i.exec(sdp);
      if (!m) return sdp;
      return sdp.replace(new RegExp('a=fmtp:' + m[1] + ' ([^\\r\\n]*)'), (line, p) => (/stereo=1/.test(p) ? line : line + ';stereo=1;sprop-stereo=1'));
    },
    close() {
      stopMic();
      pc = null;
      unwait();
      spkBtn.hidden = micBtn.hidden = true;
    },
  };
}
