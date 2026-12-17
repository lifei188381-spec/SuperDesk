// 主题：跟随系统（默认）/ 深色 / 浅色，Naive UI + SuperDesk 品牌色。选择存在 localStorage（sd_theme），各窗口共用
import { reactive, computed, watch } from 'vue';
import { darkTheme, zhCN, dateZhCN, createDiscreteApi } from 'naive-ui';

export const BRAND = '#A32931';
export const themeOverrides = {
  common: {
    primaryColor: BRAND,
    primaryColorHover: '#B8333B',
    primaryColorPressed: '#8A2229',
    primaryColorSuppl: '#8A2229',
    infoColor: '#4c8dff',
    warningColor: '#f59f00',
    errorColor: '#f0525a',
    successColor: BRAND,
    borderRadius: '8px',
    borderRadiusSmall: '6px',
    fontFamily: '-apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", "Segoe UI", sans-serif',
    fontFamilyMono: 'ui-monospace, Menlo, Consolas, monospace',
    bodyColor: '#101317',
    cardColor: '#171b21',
    modalColor: '#1b2027',
    popoverColor: '#1e232b',
    tableColor: '#171b21',
    inputColor: '#0f1318',
    borderColor: '#2a313b',
    dividerColor: '#262c35',
  },
  Card: { borderRadius: '12px', paddingMedium: '18px 20px' },
  Button: { fontWeight: '500' },
  Message: {
    borderRadius: '10px',
    padding: '8px 14px',
    fontSize: '13px',
    colorInfo: '#1e232c',
    colorSuccess: '#1e232c',
    colorWarning: '#1e232c',
    colorError: '#1e232c',
    textColorInfo: '#eef1f7',
    textColorSuccess: '#eef1f7',
    textColorWarning: '#eef1f7',
    textColorError: '#eef1f7',
    boxShadowInfo: '0 8px 24px rgba(0,0,0,.38), 0 0 0 1px #2e3542',
    boxShadowSuccess: '0 8px 24px rgba(0,0,0,.38), 0 0 0 1px #2e3542',
    boxShadowWarning: '0 8px 24px rgba(0,0,0,.38), 0 0 0 1px #2e3542',
    boxShadowError: '0 8px 24px rgba(0,0,0,.38), 0 0 0 1px #2e3542',
  },
  Tooltip: {
    borderRadius: '10px',
    padding: '8px 12px',
    color: '#1b2028',
    textColor: '#eef1f7',
    boxShadow: '0 8px 24px rgba(0,0,0,.42), 0 0 0 1px #2e3542',
  },
};

const common = { ...themeOverrides.common };
for (const k of ['bodyColor', 'cardColor', 'modalColor', 'popoverColor', 'tableColor', 'inputColor', 'borderColor', 'dividerColor']) delete common[k];
export const lightOverrides = {
  ...themeOverrides,
  common: { ...common, bodyColor: '#f4f6f9', cardColor: '#ffffff', modalColor: '#ffffff', popoverColor: '#ffffff', tableColor: '#ffffff', inputColor: '#ffffff', borderColor: '#dde2e8', dividerColor: '#e6e9ee' },
  Message: {
    borderRadius: '10px',
    padding: '8px 14px',
    fontSize: '13px',
    colorInfo: '#ffffff',
    colorSuccess: '#ffffff',
    colorWarning: '#ffffff',
    colorError: '#ffffff',
    textColorInfo: '#181c24',
    textColorSuccess: '#181c24',
    textColorWarning: '#181c24',
    textColorError: '#181c24',
    boxShadowInfo: '0 8px 24px rgba(15,23,42,.14), 0 0 0 1px #dde2e8',
    boxShadowSuccess: '0 8px 24px rgba(15,23,42,.14), 0 0 0 1px #dde2e8',
    boxShadowWarning: '0 8px 24px rgba(15,23,42,.14), 0 0 0 1px #dde2e8',
    boxShadowError: '0 8px 24px rgba(15,23,42,.14), 0 0 0 1px #dde2e8',
  },
  Tooltip: {
    borderRadius: '10px',
    padding: '8px 12px',
    color: '#ffffff',
    textColor: '#181c24',
    boxShadow: '0 8px 24px rgba(15,23,42,.14), 0 0 0 1px #dde2e8',
  },
};

// ---------- 深色 / 浅色 / 跟随系统 ----------
const mq = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;
const saved = () => { try { return localStorage.getItem('sd_theme') || 'system'; } catch (e) { return 'system'; } };
export const themeState = reactive({ mode: saved(), sysDark: mq ? mq.matches : true });
if (mq) mq.addEventListener('change', (e) => { themeState.sysDark = e.matches; });
// 别的窗口（主窗口 / 文件传输）改了主题，这边跟着变
window.addEventListener('storage', (e) => { if (e.key === 'sd_theme') themeState.mode = saved(); });
export const isDark = computed(() => (themeState.mode === 'system' ? themeState.sysDark : themeState.mode !== 'light'));
// 客户端里：把主题告诉被控端，本机的远程连接浮窗跟着用同样的深浅色（网页里没有这个接口，直接跳过）
function syncNative(mode) {
  try { const t = window.__TAURI__; if (t && t.core) t.core.invoke('set_ui_theme', { mode }).catch(() => {}); } catch (e) {}
}
syncNative(themeState.mode);

export function setTheme(mode) {
  themeState.mode = mode;
  try { localStorage.setItem('sd_theme', mode); } catch (e) {}
  syncNative(mode);
}
watch(isDark, (d) => { document.documentElement.dataset.theme = d ? 'dark' : 'light'; document.documentElement.style.colorScheme = d ? 'dark' : 'light'; }, { immediate: true });

export const providerProps = computed(() => ({ theme: isDark.value ? darkTheme : null, themeOverrides: isDark.value ? themeOverrides : lightOverrides, locale: zhCN, dateLocale: dateZhCN }));

// 组件外也能弹提示 / 对话框（轮询、命令回调里用）
const discrete = createDiscreteApi(['message', 'dialog'], { configProviderProps: providerProps });
export const message = discrete.message;
export const dialog = discrete.dialog;
export const toast = (m, ms = 4000) => message.info(String(m), { duration: ms, keepAliveOnHover: true });
