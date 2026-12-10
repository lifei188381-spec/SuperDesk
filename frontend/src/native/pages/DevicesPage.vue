<script setup>
// 我的设备：左边设备树，右边这台设备的全部操作（预览卡片 + 端口隧道）
import { computed, ref, onMounted, onBeforeUnmount } from 'vue';
import { NButton, NScrollbar } from 'naive-ui';
import { st, loggedIn, selfId, select, toggleFold } from '../store';
import { grouped, cur } from '../devices';
import { fmtCode, ago } from '@/common/fmt';
import DevicePane from '../components/DevicePane.vue';
import ReachTag from '@/common/ReachTag.vue';

const tnCount = (id) => (st.t ? st.t.tunnels.filter((x) => x.device === id).length : 0);
// 经另一台设备桥接上线的子内网设备，折叠到它的桥接点下面
const rows = computed(() => {
  void Math.floor(Date.now() / 60000);
  const out = [];
  for (const g of grouped.value.groups) {
    const gk = 'g:' + g.title, closed = st.folded.has(gk);
    out.push({ head: true, key: gk, title: `${g.title}（${g.list.length}）`, closed });
    if (closed) continue;
    const ids = new Set(g.list.map((d) => d.id));
    for (const d of g.list) {
      if (d.parent && ids.has(d.parent)) continue;
      const kids = g.list.filter((x) => x.parent === d.id);
      out.push({ d, kids: kids.length, key: gk + d.id });
      if (kids.length && !st.folded.has('d:' + d.id)) kids.forEach((k) => out.push({ d: k, kids: 0, child: true, key: gk + k.id }));
    }
  }
  return out;
});
const tip = (d) => `${d.name}\n设备码 ${fmtCode(d.id)}${d.lan ? '\n内网地址 ' + d.lan : ''}${d.via ? '\n经 ' + d.via + ' 桥接上线' : ''}${d.last ? '\n上次连接 ' + new Date(d.last).toLocaleString() : ''}`;
// 窄窗口一次只放得下一栏：点了设备才换到右边那栏，“‹ 设备列表”回来（宽窗口两栏都在，这个量不起作用）
const paneOpen = ref(false);
const open = (id) => { select(id); paneOpen.value = true; };
const when = (d) => (d.last ? ago(d.last) : !d.online && d.seen ? '离线' : '');
// 宽度分配：右边详情卡片至少 PANE_MIN，左边列表在 TREE_MIN～TREE_MAX 之间让着它；两栏都放不下就一次只放一栏。
// 列表窄到 NOIP 以下时，每行第二行只留设备码，内网地址先藏起来（悬停整行的提示里仍有）
const TREE_MIN = 180, TREE_MAX = 340, PANE_MIN = 380, GAP = 14, NOIP = 290;
const box = ref(null), boxW = ref(1000);
const single = computed(() => boxW.value < TREE_MIN + GAP + PANE_MIN);
const noIp = computed(() => !single.value && Math.min(TREE_MAX, boxW.value - GAP - PANE_MIN) < NOIP);
let ro = null;
onMounted(() => {
  if (!box.value) return;
  boxW.value = box.value.clientWidth || 1000;
  ro = new ResizeObserver(([e]) => { if (e.contentRect.width > 0) boxW.value = e.contentRect.width; });
  ro.observe(box.value);
});
onBeforeUnmount(() => ro?.disconnect());
</script>

<template>
  <section ref="box" class="devs" :class="{ 'pane-open': paneOpen && cur, single, noip: noIp }">
    <template v-if="st.t">
      <div class="treebox"><n-scrollbar class="tree">
        <div class="tin">
          <div v-if="!loggedIn" class="nolog">没登录：这里是记在这台电脑上的设备。<n-button text type="primary" size="small" @click="st.loginOpen = true">登录</n-button>后还有账号名下的设备和在线状态。</div>
          <div v-if="!rows.length" class="empty">{{ loggedIn ? '还没有设备' : '还没有记下设备。在“首页”凭设备码连过的，会记在这里。' }}</div>
          <template v-for="r in rows" :key="r.key">
            <div v-if="r.head" class="tg" @click="toggleFold(r.key)"><i>{{ r.closed ? '▸' : '▾' }}</i><span>{{ r.title }}</span></div>
            <div v-else class="tr" :class="{ off: !r.d.online || r.d.unk, on: cur && r.d.id === cur.id, child: r.child }" :title="tip(r.d)" @click="open(r.d.id)">
              <i class="fold" @click.stop="r.kids && toggleFold('d:' + r.d.id)">{{ r.kids ? (st.folded.has('d:' + r.d.id) ? '▸' : '▾') : '' }}</i>
              <span class="dot" :class="{ on: r.d.online && !r.d.unk }" :title="r.d.unk ? '没登录，不知道在不在线' : r.d.online ? '在线' : '离线'"></span>
              <div class="body">
                <div class="l1">
                  <span class="tn1">{{ (r.d.remark || r.d.name) + (r.d.id === selfId ? '（本机）' : '') }}</span>
                  <reach-tag v-if="r.d.id !== selfId && !r.d.unk" :d="r.d" />
                  <span v-if="r.kids" class="muted" :title="r.kids + ' 台子内网设备'">+{{ r.kids }}</span>
                  <span v-if="tnCount(r.d.id)" class="cnt" title="隧道数">{{ tnCount(r.d.id) }}</span>
                  <span v-if="when(r.d)" class="muted w" :title="r.d.last ? '上次连接' : ''">{{ when(r.d) }}</span>
                </div>
                <div class="tn2">{{ fmtCode(r.d.id) }}<span v-if="r.d.lan" class="ip"> · {{ r.d.lan }}</span></div>
              </div>
            </div>
          </template>
        </div>
      </n-scrollbar></div>
      <div class="panebox"><a class="back" @click="paneOpen = false">‹ 设备列表</a><n-scrollbar class="pane" content-style="padding-right:14px">
        <div v-if="!cur" class="empty">在左边选一台设备。<br><br>在“首页”输入设备码连过的设备会记在左边；在另一台电脑上装好 SuperDesk 并登录同一个账号，它也会出现在左边。</div>
        <device-pane v-else :key="cur.id" :d="cur" />
      </n-scrollbar></div>
    </template>
  </section>
</template>

<style scoped>
.devs{flex:1;min-width:0;display:flex;gap:14px;height:100%}
/* 设备列表：最宽 340px，窗口变窄时先缩列表（最窄 180px），右边详情至少 380px，免得卡片里的标题、标签挤在一起。数值和脚本里的 TREE_* / PANE_MIN 一致 */
.treebox{flex:0 1 340px;min-width:180px;max-width:340px;height:100%}
.tree{height:100%;background:var(--card);border:1px solid var(--line);border-radius:12px}
/* 详情区的滚动条放在内容右边单独留出的 14px 里（整块往右伸 14px，内容宽度不变），不压在卡片边上 */
.panebox{flex:1 1 0;min-width:380px;height:100%;margin-right:-14px}
.devs.noip .ip{display:none}
/* 右边多留一点给滚动条，免得压在行上 */
.tin{padding:8px 13px 8px 8px}
.nolog{margin:2px 2px 8px;padding:8px 10px;border-radius:8px;background:var(--hover);color:var(--muted);font-size:12px;line-height:1.6}
.tg{display:flex;align-items:center;gap:6px;padding:8px 8px 4px;font-size:12px;font-weight:600;color:var(--muted);cursor:pointer}
.tg i,.fold{font-style:normal;width:12px;display:inline-block;text-align:center;font-size:10px;color:var(--muted);flex:none}
.tr{display:flex;align-items:flex-start;gap:7px;padding:7px 8px;border-radius:8px;cursor:pointer;transition:background .12s}
.tr:hover{background:var(--hover)}
.tr.on{background:rgba(163,41,49,.16)}
.tr.child{margin-left:18px}
.dot{width:9px;height:9px;border-radius:50%;background:#5c6570;flex:none;margin-top:6px}
.dot.on{background:var(--ok);box-shadow:0 0 6px rgba(47,179,68,.6)}
.body{min-width:0;flex:1}
.l1{display:flex;align-items:baseline;gap:6px}
.tn1{flex:1;font-weight:600;font-size:13.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.tr.off .tn1{color:var(--muted)}
.tn2{font:11.5px var(--mono);color:var(--muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.w{font-size:11.5px;flex:none}
.cnt{display:inline-block;min-width:16px;padding:0 4px;border-radius:8px;background:var(--brand);color:#fff;font-size:11px;line-height:16px;text-align:center}
.pane{height:100%}
.back{display:none}
/* 两栏放不下（按这一页自己的宽度算，不看窗口）：一次只放一栏 */
.devs.single .treebox{flex:1 1 auto;min-width:0;max-width:none}
.devs.single .panebox{display:none;flex-direction:column;min-width:0}
.devs.single .pane{flex:1;min-height:0;height:auto}
.devs.single.pane-open .treebox{display:none}
.devs.single.pane-open .panebox{display:flex}
.devs.single .back{display:block;flex:none;padding:2px 2px 10px;font-size:13.5px;color:var(--muted);cursor:pointer}
.devs.single .back:hover{color:var(--fg)}
</style>
