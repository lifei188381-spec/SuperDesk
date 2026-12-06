// 文件传输窗口的公共部分：注入参数、命令、格式化、图标
import { h, ref } from 'vue';
import { NInput } from 'naive-ui';
import { message, dialog } from '@/common/theme';

export const FT = window.__SD_FT || { id: 0, remoteName: '远端', localName: '本机' };
export const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
export const toast = (t, ms = 3200) => message.info(String(t), { duration: ms });
export { fmtBytes as fmtSize } from '@/common/fmt';
const pad = (n) => String(n).padStart(2, '0');
export const fmtDate = (ms) => { if (!ms) return ''; const d = new Date(ms); return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`; };
export const typeOf = (it) => (it.dir ? '文件夹' : (/\.([^.\\/]{1,8})$/.exec(it.name) || [, '文件'])[1].toLowerCase());
export function fmtWhen(sec) {
  if (!sec) return '';
  const d = new Date(sec * 1000), n = new Date();
  const hm = pad(d.getHours()) + ':' + pad(d.getMinutes());
  return d.toDateString() === n.toDateString() ? hm : (d.getMonth() + 1) + '-' + d.getDate() + ' ' + hm;
}
// 输入框对话框（代替 window.prompt：有的系统 WebView 不支持 prompt）
export function prompt(title) {
  return new Promise((resolve) => {
    const v = ref('');
    let done = false;
    const finish = (x) => { if (!done) { done = true; resolve(x); } };
    const d = dialog.create({
      title, showIcon: false, positiveText: '确定', negativeText: '取消', autoFocus: true,
      content: () => h(NInput, { value: v.value, 'onUpdate:value': (x) => (v.value = x), autofocus: true, onKeydown: (e) => { if (e.key === 'Enter') { finish(v.value); d.destroy(); } } }),
      onPositiveClick: () => finish(v.value), onNegativeClick: () => finish(null), onClose: () => finish(null), onMaskClick: () => finish(null), onAfterLeave: () => finish(null),
    });
  });
}

export const ICON_DIR = '<svg class="ico" viewBox="0 0 24 24"><path d="M2.5 6.5a2 2 0 0 1 2-2h4.2l2 2.2h8.8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-15a2 2 0 0 1-2-2z" fill="#f2b84b"/></svg>';
export const ICON_FILE = '<svg class="ico" viewBox="0 0 24 24"><path d="M6 2.8h8l4.5 4.5V20a1.2 1.2 0 0 1-1.2 1.2H6A1.2 1.2 0 0 1 4.8 20V4A1.2 1.2 0 0 1 6 2.8z" fill="none" stroke="#8b94a3" stroke-width="1.5"/><path d="M14 3v4.5h4.5" fill="none" stroke="#8b94a3" stroke-width="1.5"/></svg>';
// 常用位置的图标（按种类）
export const PLACE_ICON = {
  computer: '<svg viewBox="0 0 24 24"><rect x="3" y="4.5" width="18" height="12" rx="1.6" fill="#3aa0e8"/><path d="M9 20h6M12 16.5V20" stroke="#7c8696" stroke-width="1.8" stroke-linecap="round"/></svg>',
  drive: '<svg viewBox="0 0 24 24"><rect x="3" y="9" width="18" height="8.5" rx="1.8" fill="#8a94a6"/><rect x="5" y="6" width="14" height="4" rx="1" fill="#b3bac6"/><circle cx="17.5" cy="13.3" r="1.1" fill="#7be08f"/></svg>',
  home: '<svg viewBox="0 0 24 24"><path d="M3.5 11.5L12 4l8.5 7.5V20a1 1 0 0 1-1 1h-5v-6h-5v6h-5a1 1 0 0 1-1-1z" fill="#6f8fd8"/></svg>',
  desktop: '<svg viewBox="0 0 24 24"><rect x="3" y="4.5" width="18" height="13" rx="1.6" fill="#2f8fd6"/><rect x="3" y="14.5" width="18" height="3" fill="#1c6fb0"/><rect x="5" y="6.5" width="4" height="3" rx=".6" fill="#bfe2fb"/></svg>',
  docs: '<svg viewBox="0 0 24 24"><rect x="5" y="3" width="14" height="18" rx="1.6" fill="#7f9bc4"/><path d="M8 8h8M8 11.5h8M8 15h5" stroke="#fff" stroke-width="1.5" stroke-linecap="round"/></svg>',
  downloads: '<svg viewBox="0 0 24 24" fill="none" stroke="#2aa58a" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 4v11M7.5 10.5L12 15l4.5-4.5M5 19.5h14"/></svg>',
  pictures: '<svg viewBox="0 0 24 24"><rect x="3" y="4.5" width="18" height="15" rx="2" fill="#3f8ee6"/><circle cx="8.5" cy="9.5" r="1.7" fill="#fff"/><path d="M4.5 18l5-5.5 3.5 3.5 2.5-2.5 4 4.5z" fill="#fff"/></svg>',
  videos: '<svg viewBox="0 0 24 24"><rect x="3" y="4.5" width="18" height="15" rx="2" fill="#6f7a8c"/><path d="M10 8.8v6.4l5.4-3.2z" fill="#fff"/></svg>',
  music: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9" fill="#e0607e"/><path d="M10.2 16.2V8.6l5-1.2v6.8" fill="none" stroke="#fff" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/><circle cx="8.8" cy="16.2" r="1.5" fill="#fff"/><circle cx="13.8" cy="14.2" r="1.5" fill="#fff"/></svg>',
};
