// 网页控制台自己的 Naive UI 主题与提示：在共用主题（common/theme.js，原生端也在用，不能动它的值）之上再盖一层，
// 把组件调成控制台的品牌气质——更深的底、更细的线、更大的圆角，成功色用绿（共用主题里成功色是品牌红）。
import { computed } from 'vue';
import { darkTheme, zhCN, dateZhCN, createDiscreteApi } from 'naive-ui';
import { themeOverrides, lightOverrides, isDark } from '@/common/theme';

const GREEN = { successColor: '#2fb344', successColorHover: '#3cc653', successColorPressed: '#27983a', successColorSuppl: '#27983a' };
// 深色主题里 Naive 默认把实心按钮的字做成黑色，压在品牌红上看不清：统一成白字
const WHITE_BTN = {};
for (const t of ['Primary', 'Info', 'Success', 'Warning', 'Error']) for (const s of ['', 'Hover', 'Pressed', 'Focus', 'Disabled']) WHITE_BTN[`textColor${s}${t}`] = '#fff';
const SHAPE = {
  Card: { borderRadius: '14px', paddingMedium: '20px 22px', paddingSmall: '14px 16px', titleFontSizeMedium: '15.5px', titleFontSizeSmall: '14.5px', titleFontWeight: '600' },
  Button: { fontWeight: '500', borderRadiusTiny: '6px', borderRadiusSmall: '8px', borderRadiusMedium: '9px', borderRadiusLarge: '11px', ...WHITE_BTN },
  Input: { borderRadius: '9px' },
  Tag: { borderRadius: '6px' },
  Dialog: { borderRadius: '16px', padding: '22px 24px', titleFontSize: '16px' },
  Message: { borderRadius: '10px', padding: '10px 16px' },
  Dropdown: { borderRadius: '10px', optionHeightMedium: '36px', padding: '6px' },
  Popover: { borderRadius: '10px' },
  Tooltip: { borderRadius: '8px' },
  Drawer: { bodyPadding: '0' },
  DataTable: { thFontWeight: '600', borderRadius: '10px' },
};
const dark = {
  ...themeOverrides, ...SHAPE,
  common: {
    ...themeOverrides.common, ...GREEN,
    bodyColor: '#0e1116', cardColor: '#171b22', modalColor: '#181c23', popoverColor: '#1d222a', tableColor: '#171b22', tableHeaderColor: '#1a1f27',
    inputColor: '#0f1318', borderColor: '#262c36', dividerColor: '#222831', actionColor: '#1a1f27',
    textColorBase: '#e8ebef', textColor1: '#eef0f3', textColor2: '#dfe3e8', textColor3: '#8d96a3', placeholderColor: '#5a6370',
    borderRadius: '9px', borderRadiusSmall: '7px',
  },
  DataTable: { ...SHAPE.DataTable, thColor: '#1a1f27', tdColor: 'transparent', tdColorHover: 'rgba(255,255,255,.035)', borderColor: '#222831' },
};
const light = {
  ...lightOverrides, ...SHAPE,
  common: { ...lightOverrides.common, ...GREEN, bodyColor: '#f3f5f8', borderRadius: '9px', borderRadiusSmall: '7px' },
};

export const providerProps = computed(() => ({ theme: isDark.value ? darkTheme : null, themeOverrides: isDark.value ? dark : light, locale: zhCN, dateLocale: dateZhCN }));

// 组件外也能弹提示 / 对话框（信令回调、打开远控时用）
const discrete = createDiscreteApi(['message', 'dialog'], {
  configProviderProps: providerProps,
  messageProviderProps: { placement: 'top', max: 4, keepAliveOnHover: true },
});
export const message = discrete.message;
export const dialog = discrete.dialog;
export const errText = (e) => String((e && e.message) || e || '').replace(/^Error:\s*/, '') || '出错了';
export async function copyText(text, okMsg) {
  try {
    if (navigator.clipboard && window.isSecureContext) await navigator.clipboard.writeText(text);
    else {
      // 非 https（内网直连 IP）下没有剪贴板接口：退回选中再复制
      const ta = document.createElement('textarea');
      ta.value = text; ta.setAttribute('readonly', ''); ta.style.cssText = 'position:fixed;left:-999px;top:0;opacity:0';
      document.body.append(ta); ta.select();
      const ok = document.execCommand('copy'); ta.remove();
      if (!ok) throw new Error('copy');
    }
    message.success(okMsg || '已复制');
  } catch (e) { message.error('复制失败，请手动选中复制'); }
}
