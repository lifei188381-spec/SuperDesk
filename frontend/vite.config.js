import { defineConfig } from 'vite';
import vue from '@vitejs/plugin-vue';
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';

// 两套产物：
//   --mode native → native/ui/v/（原生端主窗口 index.html + 文件传输窗口 files.html + 会议窗口 meet.html + 会议室模式的全屏页 room.html，被 Tauri 打进程序里）
//   --mode web    → web/console/（网页控制台，由服务器静态托管，地址 /console/；另有参会页 meet.html，会议链接 /m/<房间号> 跳到它；手机扫码当摄像头的 phone.html；手机遥控会议大屏的 roomctl.html）
// 全部本地打包、相对路径引用，不依赖任何 CDN（被控端和内网环境可能上不了外网）。
// 网页控制台里的管理页、诊断页是异步组件（WebApp.vue 里的 import()），各自单独成包，管理员点进去才下载。
const here = fileURLToPath(new URL('.', import.meta.url));
export default defineConfig(({ mode }) => {
  const web = mode === 'web';
  const root = resolve(here, web ? 'web' : 'native');
  // npm run dev:web 时把控制台以外的东西都转给本地联调用的服务器（SD_SERVER=http://127.0.0.1:端口）。
  // 开发时控制台在 /，它引用的“上一级”（../telemetry.js、../icon.svg、远控舞台 ../remote.html?go=1 …）也就都落在 / 下。
  const target = process.env.SD_SERVER;
  const proxy = web && target ? {
    '^/(api|releases|vendor|site)/': target,
    '/download': target,
    // 根目录下的静态文件：远控舞台和它的脚本样式、采集脚本、图标、manifest……（index.html 是控制台自己，不转）
    '^/(?!index\\.html)[\\w.-]+\\.(js|css|html|svg|png|ico|webmanifest|ps1)(\\?.*)?$': target,
    '/ws': { target: target.replace(/^http/, 'ws'), ws: true },
    '/ssh': { target: target.replace(/^http/, 'ws'), ws: true },
    '/meet': { target: target.replace(/^http/, 'ws'), ws: true },
    '/tunnel': { target: target.replace(/^http/, 'ws'), ws: true },
  } : undefined;
  return {
    root,
    base: './',
    publicDir: false,
    plugins: [vue()],
    resolve: { alias: { '@': resolve(here, 'src') } },
    // 打包时间：控制台“账号 → 关于”里显示，方便确认浏览器拿到的是不是新的一版
    define: { __SD_FRONT_BUILD__: JSON.stringify(new Date().toISOString().slice(0, 16).replace('T', ' ') + ' UTC') },
    server: { proxy },
    build: {
      outDir: resolve(here, web ? '../web/console' : '../native/ui/v'),
      emptyOutDir: true,
      target: 'es2020',
      chunkSizeWarningLimit: 900,
      reportCompressedSize: false,
      rollupOptions: {
        input: web
          ? { index: resolve(root, 'index.html'), meet: resolve(root, 'meet.html'), phone: resolve(root, 'phone.html'), roomctl: resolve(root, 'roomctl.html') }
          : { index: resolve(root, 'index.html'), files: resolve(root, 'files.html'), meet: resolve(root, 'meet.html'), room: resolve(root, 'room.html'), 'meet-float': resolve(root, 'meet-float.html'), 'meet-chat': resolve(root, 'meet-chat.html'), 'meet-annotate': resolve(root, 'meet-annotate.html') },
      },
    },
  };
});
