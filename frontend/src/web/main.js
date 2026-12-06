import { createApp } from 'vue';
import WebApp from './WebApp.vue';
import '@/common/base.css';
import './web.css';
import { tele } from './sig';

const app = createApp(WebApp);
// 组件里没接住的异常：记进飞行记录仪并把出事前后的记录整包传上去（window.SDT 不存在时这两句什么都不做）。
// 设了这个处理函数后 Vue 不再自己往控制台打，所以这里照样打一份，开发时看得见
app.config.errorHandler = (err, inst, info) => {
  try { console.error('[SuperDesk 控制台] 组件出错（' + info + '）', err); } catch (e) {}
  tele.error('err.vue', { msg: String((err && err.message) || err).slice(0, 500), stack: String((err && err.stack) || '').slice(0, 2000), info: String(info || '') });
  tele.incident('err.vue');
};
app.mount('#app');
