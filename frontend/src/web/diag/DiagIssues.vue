<script setup>
// 问题：同类错误 / 事故归并成一条。列表看“什么问题、出了多少次、涉及多少设备和哪些版本”；
// 点开看归并记录、名下的各次事故，以及一次事故的完整事件时间线（默认最近一次）。可以标记已解决、写备注。
import { ref, computed, watch } from 'vue';
import { NSpin, NButton, NInput, NDrawer, NDrawerContent } from 'naive-ui';
import { message, errText } from '../ui';
import { call } from '../sig';
import SvgIcon from '../SvgIcon.vue';
import EventTimeline from './EventTimeline.vue';
import { useRpc, arr, obj, num, ts, since, srcName, buildsOf, idCount, pretty } from './util';

const props = defineProps({ days: { type: Number, default: 3 }, tick: { type: Number, default: 0 }, item: { type: String, default: '' } });
const emit = defineEmits(['open', 'close']);

const STATUS = [['open', '未解决'], ['resolved', '已解决'], ['all', '全部']];
const status = ref('open'), kw = ref('');
const list = useRpc([]);
// 问题不常出现：列表至少看 14 天，时间范围选得更短也不把它们藏掉
const load = () => list.run({ type: 'tele-issues', status: status.value, days: Math.max(14, props.days) });
watch(() => [props.days, props.tick, status.value], load, { immediate: true });
const rows = computed(() => {
  const q = kw.value.trim().toLowerCase();
  return arr(list.data.value).filter((x) => x && x.key && (!q || String(x.title || '').toLowerCase().includes(q) || String(x.note || '').toLowerCase().includes(q) || String(x.src || '').includes(q)));
});

// ---------- 详情 ----------
const det = useRpc(null), inc = useRpc([]);
const curInc = ref(''), note = ref(''), saving = ref(false);
const issue = computed(() => obj(obj(det.data.value).issue));
const incidents = computed(() => arr(obj(det.data.value).incidents).filter((x) => x && x.inc));
const events = computed(() => (curInc.value && curInc.value !== lastInc.value ? arr(inc.data.value) : arr(obj(det.data.value).events)));
// 服务器随详情给的是最近一次事故的事件
const lastInc = computed(() => issue.value.lastInc || (incidents.value[0] && incidents.value[0].inc) || '');
const evBusy = computed(() => curInc.value && curInc.value !== lastInc.value && inc.busy.value);
const evErr = computed(() => (curInc.value && curInc.value !== lastInc.value ? inc.err.value : ''));
async function openIssue(key) {
  det.data.value = null; curInc.value = ''; inc.data.value = [];
  const r = await det.run({ type: 'tele-issue', key });
  if (r && r.issue) { note.value = r.issue.note || ''; curInc.value = r.issue.lastInc || ''; }
}
watch(() => props.item, (k) => { if (k) openIssue(k); }, { immediate: true });
watch(() => props.tick, () => { if (props.item) openIssue(props.item); });
function pickInc(id) {
  curInc.value = id;
  if (id !== lastInc.value) inc.run({ type: 'tele-events', inc: id, limit: 400 });
}
async function setIssue(patch, okMsg) {
  if (saving.value || !props.item) return;
  saving.value = true;
  try {
    const it = await call({ type: 'tele-issue-set', key: props.item, ...patch });
    if (it && typeof it === 'object' && det.data.value) det.data.value = { ...det.data.value, issue: { ...issue.value, ...it } };
    message.success(okMsg);
    load();
  } catch (e) { message.error('没有保存：' + errText(e)); }
  saving.value = false;
}
const envText = (e) => (typeof e === 'string' ? e : e && typeof e === 'object' ? e.summary || pretty(e) : '');
const show = computed(() => !!props.item);
</script>

<template>
  <div>
    <div class="dg-tools">
      <div class="seg"><button v-for="s in STATUS" :key="s[0]" type="button" :class="{ on: status === s[0] }" @click="status = s[0]">{{ s[1] }}</button></div>
      <n-input v-model:value="kw" size="small" clearable placeholder="在标题和备注里找" :input-props="{ spellcheck: false }" />
      <span class="grow"></span>
      <span v-if="list.done.value" class="muted num">{{ rows.length }} 个问题</span>
    </div>
    <div v-if="list.err.value" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">问题列表没查出来：{{ list.err.value }}</div></div>
    <div v-else-if="!list.done.value" class="dg-busy"><n-spin size="small" />正在查询…</div>
    <div v-else-if="!rows.length" class="dg-none">
      <b>{{ status === 'open' ? '没有未解决的问题' : '没有符合条件的问题' }}</b>
      {{ kw ? '换个关键字试试。' : status === 'open' ? '各端一报错或上传事故，就会归并成一条出现在这里。' : '' }}
    </div>
    <div v-else class="dg-list" :style="list.busy.value ? 'opacity:.6' : ''">
      <button v-for="x in rows" :key="x.key" type="button" class="dg-item" :class="{ on: x.key === item }" @click="emit('open', 'issues', x.key)">
        <span class="dg-mark" :class="{ ok: x.status === 'resolved' }" :title="x.status === 'resolved' ? '已解决' : '未解决'"></span>
        <span class="dg-item-b">
          <span class="dg-item-t">{{ x.title || '（没有标题）' }}</span>
          <span class="dg-item-m">
            <span class="chip">{{ srcName(x.src) }}</span>
            <span v-if="x.reopened" class="chip warn">解决后又出现</span>
            <span v-if="idCount(x) != null">涉及 {{ idCount(x) }} 个设备 / 浏览器</span>
            <span v-for="b in buildsOf(x.builds).slice(0, 3)" :key="b[0]" class="chip mono" :title="'这个版本上出现 ' + (b[1] || '?') + ' 次'">{{ b[0] }}</span>
            <span v-if="buildsOf(x.builds).length > 3">等 {{ buildsOf(x.builds).length }} 个版本</span>
            <span v-if="x.note" class="ell" style="max-width:260px" :title="x.note">备注：{{ x.note }}</span>
          </span>
        </span>
        <span class="dg-item-r"><b>{{ num(x.count) }}<small style="font-size:11px;font-weight:400;color:var(--muted)"> 次</small></b><span :title="'最近 ' + ts(x.last) + '，最早 ' + ts(x.first)">{{ since(x.last) }}</span></span>
      </button>
    </div>

    <n-drawer :show="show" placement="right" width="min(940px, 100vw)" :auto-focus="false" @update:show="(v) => { if (!v) emit('close'); }">
      <n-drawer-content closable :native-scrollbar="true">
        <template #header>问题详情</template>
        <div class="dg-dw">
          <div v-if="det.err.value" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">这个问题没查出来：{{ det.err.value }}</div></div>
          <div v-else-if="!det.done.value || det.busy.value && !issue.key" class="dg-busy"><n-spin size="small" />正在读取…</div>
          <template v-else>
            <div>
              <h3 class="sel-text">{{ issue.title || '（没有标题）' }}</h3>
              <div class="dg-item-m" style="margin-top:8px">
                <span class="chip" :class="issue.status === 'resolved' ? 'ok' : 'bad'">{{ issue.status === 'resolved' ? '已解决' : '未解决' }}</span>
                <span v-if="issue.reopened" class="chip warn">解决后又出现</span>
                <span class="chip">{{ srcName(issue.src) }}</span>
                <span class="mono sel-text" title="问题的归并 key，命令行 sdlog issue 用它">{{ issue.key }}</span>
              </div>
            </div>
            <dl class="dg-kv">
              <div><dt>出现次数</dt><dd class="num">{{ num(issue.count) }}</dd></div>
              <div><dt>涉及设备 / 浏览器</dt><dd class="num">{{ idCount(issue) == null ? '—' : idCount(issue) }}</dd></div>
              <div><dt>最近出现</dt><dd>{{ ts(issue.last) }}</dd></div>
              <div><dt>最早出现</dt><dd>{{ ts(issue.first) }}</dd></div>
            </dl>
            <div v-if="buildsOf(issue.builds).length">
              <h4>涉及的版本</h4>
              <div class="dg-acts"><span v-for="b in buildsOf(issue.builds)" :key="b[0]" class="chip mono">{{ b[0] }}<template v-if="b[1]"> × {{ b[1] }}</template></span></div>
            </div>
            <div v-if="arr(issue.envs).length">
              <h4>出现过的环境</h4>
              <ul class="is-envs"><li v-for="(e, i) in arr(issue.envs)" :key="i" class="sel-text">{{ envText(e) }}</li></ul>
            </div>
            <div>
              <h4>处理</h4>
              <n-input v-model:value="note" type="textarea" :autosize="{ minRows: 2, maxRows: 6 }" :maxlength="500" placeholder="备注：原因、在哪个版本修的、怎么绕过…" />
              <div class="dg-acts" style="margin-top:10px">
                <n-button v-if="issue.status !== 'resolved'" type="primary" size="small" :loading="saving" @click="setIssue({ status: 'resolved', note }, '已标记为已解决（再出现会自动重新打开）')"><template #icon><svg-icon name="check" :size="15" /></template>标记已解决</n-button>
                <n-button v-else size="small" :loading="saving" @click="setIssue({ status: 'open', note }, '已重新打开')">重新打开</n-button>
                <n-button size="small" :disabled="saving || note === (issue.note || '')" @click="setIssue({ status: issue.status === 'resolved' ? 'resolved' : 'open', note }, '备注已保存')">保存备注</n-button>
              </div>
            </div>
            <div v-if="incidents.length">
              <h4>事故<span class="hint">每次出事整包上传的现场，共 {{ incidents.length }} 次（最多列最近 100 次）。点一条看它的时间线</span></h4>
              <div class="dg-incs">
                <button v-for="x in incidents" :key="x.inc" type="button" class="dg-inc" :class="{ on: x.inc === curInc }" @click="pickInc(x.inc)">
                  <b>{{ ts(x.t) }}</b>
                  <span class="mono">{{ x.id || '—' }}</span>
                  <span v-if="x.user">{{ x.user }}</span>
                  <span v-if="x.build" class="mono">{{ x.build }}</span>
                  <span v-if="x.trigger" class="mono">{{ x.trigger }}</span>
                  <span v-if="envText(x.env)" class="ell" style="flex:1 1 200px">{{ envText(x.env) }}</span>
                  <span v-if="x.note" style="flex-basis:100%;color:var(--fg)">用户说：{{ x.note }}</span>
                </button>
              </div>
            </div>
            <div>
              <h4>{{ curInc && curInc !== lastInc ? '这次事故的事件' : '最近一次事故的事件' }}<span class="hint">出事前后各端环形缓冲里的记录</span></h4>
              <div v-if="evErr" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">事件没查出来：{{ evErr }}</div></div>
              <div v-else-if="evBusy" class="dg-busy"><n-spin size="small" />正在读取…</div>
              <event-timeline v-else :events="events" empty="这次没有随包上传的事件（只有一条错误记录时就是这样，看下面的样本）" @pick-sid="emit('open', 'sessions', $event)" @pick-id="emit('open', 'env', $event)" />
            </div>
            <details v-if="issue.sample">
              <summary class="tlink">归并时留的样本事件</summary>
              <pre class="dg-pre sel-text" style="margin-top:8px">{{ pretty(issue.sample) }}</pre>
            </details>
          </template>
        </div>
      </n-drawer-content>
    </n-drawer>
  </div>
</template>

<style scoped>
.is-envs{margin:0;padding-left:18px;font-size:12.5px;line-height:1.8;color:var(--muted);word-break:break-word}
</style>
