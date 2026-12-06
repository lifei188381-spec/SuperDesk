// SUPERDESK_CLIP_TEST=1 时注入远控窗口：把本机剪贴板协议（clipnative.rs）的读写走一遍，每一步的结果写进标题（程序会打印出来）
(() => {
  // 页面自己每秒都在改标题（连接状态），只设一次可能被盖掉：隔一会儿再设几遍（可能重复打印）
  const say = (s) => { for (let i = 0; i < 4; i++) setTimeout(() => { document.title = ('CLIPTEST ' + s).slice(0, 110); }, i * 400); };
  const base = (window.__SD_EMBED && window.__SD_EMBED.clipBase) || '';
  const j = (p, o) => fetch(base + p, o).then((r) => r.json());
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  setTimeout(async () => {
    try {
      say('开始 base=' + base);
      await wait(300);
      const s0 = await j('/seq');
      say('seq=' + s0.seq);
      await wait(300);
      const r0 = await j('/read');
      say('read kind=' + r0.kind + ' own=' + r0.own);
      // 剪贴板里本来就是文件：先取一遍（远端 → 本机下载目录），再把取回来的那批传回远端（原文件所在目录下的 pushed 里）
      if (r0.kind === 'files') {
        const sep = r0.files[0].path.includes('\\') ? '\\' : '/';
        const pl = await j('/pull', { method: 'POST', body: JSON.stringify({ items: r0.files, sep }) });
        say('取文件 ok=' + pl.ok + ' n=' + pl.n + ' 失败=' + (pl.failed || []).length + ' ' + (pl.msg || ''));
        await wait(300);
        const rf = await j('/read');
        say('取回后本机剪贴板=' + rf.kind + ' ' + (rf.files || []).length + ' 个，在下载目录=' + (rf.files || []).every((f) => f.path.includes('SuperDesk 剪贴板')));
        await wait(300);
        const drop = r0.files[0].path.slice(0, r0.files[0].path.lastIndexOf(sep)) + sep + 'pushed';
        const ps = await j('/push', { method: 'POST', body: JSON.stringify({ drop, sep }) });
        say('传文件 ok=' + ps.ok + ' names=' + JSON.stringify(ps.names) + ' ' + (ps.msg || ''));
      }
      await wait(300);
      const t = 'SuperDesk 剪贴板自测 ' + Date.now();
      const w = await j('/text', { method: 'POST', body: t });
      const r1 = await j('/read');
      say('写文字 ok=' + w.ok + ' 读回一致=' + (r1.text === t) + ' own=' + r1.own);
      await wait(300);
      const c = document.createElement('canvas'); c.width = 120; c.height = 80;
      const g = c.getContext('2d'); g.fillStyle = '#22aa55'; g.fillRect(0, 0, 120, 80);
      const blob = await new Promise((r) => c.toBlob(r, 'image/png'));
      const wi = await j('/image', { method: 'POST', headers: { 'Content-Type': 'application/octet-stream' }, body: await blob.arrayBuffer() });
      const r2 = await j('/read');
      const back = r2.kind === 'image' ? (await (await fetch(base + '/image')).blob()).size : 0;
      say('写图片 ok=' + wi.ok + (wi.msg ? ' ' + wi.msg : '') + ' 读回=' + r2.kind + ' ' + (r2.img ? r2.img.w + 'x' + r2.img.h : '') + ' png=' + back + ' own=' + r2.own);
      await wait(4000);
      const items = [...document.querySelectorAll('#r-clip-list .clip-it')].map((e) => e.textContent.slice(0, 30));
      say('列表=' + JSON.stringify(items) + ' 自动同步行可见=' + !document.getElementById('r-clip-auto-row').hidden);
      // 之后每 3 秒报一次列表，方便在外面改剪贴板看同步结果
      let last = '';
      setInterval(() => { const l = JSON.stringify([...document.querySelectorAll('#r-clip-list .clip-it')].slice(0, 3).map((e) => e.textContent.slice(0, 30))); if (l !== last) { last = l; say('列表=' + l); } }, 3000);
    } catch (e) { say('出错 ' + e); }
  }, 7000);
})();
