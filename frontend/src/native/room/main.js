import { createApp } from 'vue';
import RoomApp from './RoomApp.vue';
import '@/common/base.css';
import { initAutoTheme } from '@/common/autoTheme';

initAutoTheme();

const app = createApp(RoomApp);
app.config.errorHandler = (err, inst, info) => {
  try { console.error('[SuperDesk 会议室] 组件出错（' + info + '）', err); } catch (e) {}
  const T = window.SDT;
  if (T) { try { T.log('err.vue', { msg: String((err && err.message) || err).slice(0, 500), info: String(info || '') }, 'error'); T.incident('err.vue'); } catch (e) {} }
};
app.mount('#app');
