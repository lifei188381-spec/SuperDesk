import { createApp } from 'vue';
import RoomCtl from './RoomCtl.vue';
import '@/common/base.css';
import { initAutoTheme } from '@/common/autoTheme';

initAutoTheme();

const app = createApp(RoomCtl);
// 没接住的异常：记进飞行记录仪（window.SDT 不存在时什么都不做）
app.config.errorHandler = (err, inst, info) => {
  try { console.error('[SuperDesk 会议室遥控] 组件出错（' + info + '）', err); } catch (e) {}
  const T = window.SDT;
  if (T) { try { T.log('err.vue', { msg: String((err && err.message) || err).slice(0, 500), info: String(info || '') }, 'error'); T.incident('err.vue'); } catch (e) {} }
};
app.mount('#app');
