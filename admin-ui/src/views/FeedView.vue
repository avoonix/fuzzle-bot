<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'

interface OldRule {
  bans: number[]
  spare: number | null
  tagged: boolean
  threshold: number
}

interface Item {
  file: string
  sticker: string
  set: string
  title: string | null
  banned: boolean
  reason: number | null
  at: string
  score: number | null
  hide_score: number | null
  thumbnail: string
  old: OldRule | null
  ban: number | null
  visible: number | null
  hide: number | null
  trained_on: boolean
  pick: Pick | null
  added: boolean
}

type Pick = 'near_miss' | 'disagreement'

type Decision = 'ban' | 'allow' | 'hide'
type Says = 'ban' | 'hide' | 'visible'
interface Decided {
  item: Item
  decision: Decision
  submitted: boolean
}

const STORE = 'feed-decisions'
const AHEAD = 100
const PARALLEL = 3
const AFTER = 5
const OPEN = 10
const SHOWN = 100
const STEP = 0.05
const OFFSETS = [-2, -1, 0, 1, 2]
const reasons = ['banned by hand', 'banned by the old rule', 'ban confirmed', 'banned by the model']
const feeds = [
  { title: 'Banned stickers', value: 'banned' },
  { title: 'New stickers', value: 'new' },
  { title: 'Newly banned stickers', value: 'newly_banned' },
]

const feed = ref<'banned' | 'new' | 'newly_banned'>('banned')
const queue = ref<Item[]>([])
const toAdd = ref<string[]>([])
const undoable = ref<{ item: Item; decision: Decision | 'skip' }[]>([])
const decided = ref<Decided[]>(JSON.parse(localStorage.getItem(STORE) ?? '[]'))
const hideAsBan = ref(true)
const before = ref<[string, string]>()
const running = ref(0)
const exhausted = ref(false)
const error = ref<string>()
let generation = 0

const open = computed(() => decided.value.filter((d) => !d.submitted))
const sideOf = (decision: Decision) => (decision === 'allow' ? 'allow' : 'ban')
const column = (side: Decision) => decided.value.filter((d) => sideOf(d.decision) === side).reverse()

const oldBans = (old: OldRule, threshold = old.threshold) => {
  const bans = old.bans.filter((score) => score >= threshold)
  return !old.tagged && bans.length > 0 && (old.spare === null || old.spare < Math.min(...bans))
}
const hidOutput = (item: Item) => item.hide_score !== null && item.hide !== null && item.hide_score >= item.hide
const says = (item: Item, banShift = 0, hideShift = 0): Says | undefined => {
  if (item.score === null || item.ban === null || item.visible === null) return undefined
  if (item.score >= item.ban + banShift) return 'ban'
  if (hidOutput(item)) return 'hide'
  return item.score >= item.visible + hideShift ? 'hide' : 'visible'
}
const modelBans = (item: Item) => says(item) === 'ban' || (hideAsBan.value && says(item) === 'hide')
const oldRight = (d: Decided) => (d.item.old && d.decision !== 'hide' ? oldBans(d.item.old) === (d.decision === 'ban') : undefined)
const modelRight = (d: Decided) => (says(d.item) && d.decision !== 'hide' ? modelBans(d.item) === (d.decision === 'ban') : undefined)

const counted = computed(() => decided.value.filter((d) => d.decision !== 'hide' && !d.item.added && !d.item.pick && !d.item.trained_on))
const hides = computed(() => {
  const list = decided.value.filter((d) => d.decision === 'hide' && !d.item.trained_on)
  return {
    of: list.length,
    hidden: list.filter((d) => says(d.item) === 'hide').length,
    output: list.filter((d) => hidOutput(d.item)).length,
    band: list.filter((d) => d.item.score !== null && d.item.visible !== null && d.item.ban !== null && d.item.score >= d.item.visible && d.item.score < d.item.ban).length,
  }
})
const added = computed(() => decided.value.filter((d) => d.item.added && !d.item.trained_on))
const picked = (pick: Pick) => decided.value.filter((d) => d.item.pick === pick && !d.item.added && !d.item.trained_on)
const agreed = (list: Decided[], right: (d: Decided) => boolean | undefined) => {
  const judged = list.filter((d) => right(d) !== undefined)
  return { right: judged.filter((d) => right(d)).length, of: judged.length }
}
const share = ({ right, of }: { right: number; of: number }) => `${right} / ${of}` + (of ? ` (${Math.round((100 * right) / of)}%)` : '')

const signTest = (a: number, b: number) => {
  const n = a + b
  const logFactorial = [0]
  for (let i = 1; i <= n; i++) logFactorial.push(logFactorial[i - 1]! + Math.log(i))
  let p = 0
  for (let i = Math.max(a, b); i <= n; i++) p += Math.exp(logFactorial[n]! - logFactorial[i]! - logFactorial[n - i]! - n * Math.LN2)
  return Math.min(1, 2 * p)
}

const verdict = computed(() => {
  const both = counted.value.filter((d) => oldRight(d) !== undefined && modelRight(d) !== undefined)
  const model = both.filter((d) => modelRight(d) && !oldRight(d)).length
  const old = both.filter((d) => oldRight(d) && !modelRight(d)).length
  const counts = `They disagree on ${model + old} of ${both.length}: the model was right on ${model}, the old rule on ${old}.`
  if (model + old === 0 || signTest(model, old) >= 0.05) return { type: 'info' as const, text: `Too close to call. ${counts}` }
  return { type: 'success' as const, text: `${model > old ? 'The model' : 'The old rule'} is better. ${counts}` }
})

const whatIf = (bansAt: (item: Item, shift: number) => boolean | undefined) =>
  OFFSETS.map((offset) => ({
    wrong: counted.value.filter((d) => d.decision === 'allow' && bansAt(d.item, offset * STEP) === true).length,
    missed: counted.value.filter((d) => d.decision === 'ban' && bansAt(d.item, offset * STEP) === false).length,
  }))
const best = (cells: { wrong: number; missed: number }[]) =>
  cells.reduce((best, cell, i) => (cell.wrong + cell.missed < cells[best]!.wrong + cells[best]!.missed ? i : best), 2)
const oldRow = computed(() => whatIf((item, shift) => (item.old ? oldBans(item.old, item.old.threshold + shift) : undefined)))
const banRow = computed(() => whatIf((item, shift) => (says(item) ? says(item, shift) === 'ban' : undefined)))
const hideRow = computed(() => whatIf((item, shift) => (says(item) ? says(item, 0, shift) !== 'visible' : undefined)))
const latest = computed(() => [...decided.value].reverse().find((d) => d.item.ban !== null)?.item)
const oldThreshold = computed(() => [...decided.value].reverse().find((d) => d.item.old)?.item.old?.threshold ?? 0.6)
const rows = computed(() => [
  { title: 'old rule, similarity threshold', now: oldThreshold.value, cells: oldRow.value, labels: ['wrong bans', 'missed'] },
  { title: 'model, ban threshold', now: latest.value?.ban, cells: banRow.value, labels: ['wrong bans', 'missed'] },
  { title: 'model, hide threshold', now: latest.value?.visible, cells: hideRow.value, labels: ['hid allowed', 'left visible'] },
])
const counts = computed(() => ({
  bans: counted.value.filter((d) => d.decision === 'ban').length,
  old: counted.value.filter((d) => d.item.old && oldBans(d.item.old)).length,
  ban: counted.value.filter((d) => says(d.item) === 'ban').length,
  hide: counted.value.filter((d) => says(d.item) === 'hide').length,
  trained: decided.value.filter((d) => d.item.trained_on).length,
}))

const request = async (url: string, init?: RequestInit) => {
  const response = await fetch(url, init)
  if (!response.ok) {
    error.value = `${url}: ${response.status} ${await response.text()}`
    throw new Error(error.value)
  }
  return response.json()
}
const post = (url: string, body: unknown) => request(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
const onPage = () => [...queue.value, ...open.value.map((d) => d.item)].map((item) => item.file).concat(toAdd.value)

// added stickers go after the next few, behind earlier additions, so nothing changes under a key on its way
const place = (item: Item) => {
  if (!item.added) return queue.value.push(item)
  let at = Math.min(queue.value.length, AFTER + 1)
  while (at < queue.value.length && queue.value[at]!.added) at++
  queue.value.splice(at, 0, item)
}

const load = async (started: number) => {
  const file = toAdd.value.shift()
  try {
    const item: Item | null = file
      ? await request(`/api/feed/item/${encodeURIComponent(file)}`)
      : await post('/api/feed/next', { feed: feed.value, before: before.value ?? null, exclude: onPage() })
    if (started !== generation) return true
    if (!file && !item) exhausted.value = true
    if (!file && item && feed.value !== 'banned') before.value = [item.at, item.sticker]
    if (item && !onPage().includes(item.file)) place({ ...item, added: !!file })
    return true
  } catch {
    // the error is shown; the next key tries again
    return false
  }
}

// the newest-first feeds' cursor needs the previous answer, so they load one at a time
const fill = () => {
  const started = generation
  const parallel = feed.value === 'banned' ? PARALLEL : 1
  while (running.value < parallel && (toAdd.value.length > 0 || (queue.value.length + running.value < AHEAD && !exhausted.value))) {
    running.value++
    load(started).then((ok) => {
      running.value--
      if (ok || started !== generation) fill()
    })
  }
}

const save = () => localStorage.setItem(STORE, JSON.stringify(decided.value.filter((d) => d.submitted)))

const submit = async (list: Decided[] = open.value) => {
  if (!list.length) return
  list.forEach((d) => (d.submitted = true))
  const files = new Set(list.map((d) => d.item.file))
  undoable.value = undoable.value.filter((u) => u.decision === 'skip' || !files.has(u.item.file))
  try {
    await post('/api/feed/confirm', { decisions: list.map((d) => [d.item.file, d.decision]) })
    save()
  } catch {
    list.forEach((d) => (d.submitted = false))
  }
}

const similar = async (item: Item, side: 'banned' | 'live') => {
  try {
    const files: string[] = await post(`/api/feed/${encodeURIComponent(item.file)}/similar`, { side, exclude: onPage() })
    toAdd.value.push(...files.filter((file) => !onPage().includes(file)))
    fill()
  } catch {
    // the error is shown
  }
}

const decide = (decision: Decision | 'skip') => {
  const item = queue.value.shift()
  if (!item) return fill()
  undoable.value.push({ item, decision })
  if (decision !== 'skip') {
    decided.value.push({ item, decision, submitted: false })
    const oldSaid = item.old ? oldBans(item.old) : undefined
    if (decision !== 'hide' && oldSaid !== undefined && oldSaid !== (decision === 'ban')) similar(item, oldSaid ? 'banned' : 'live')
    const older = (['allow', 'ban'] as Decision[]).flatMap((side) => {
      const list = open.value.filter((o) => sideOf(o.decision) === side)
      return list.slice(0, Math.max(0, list.length - OPEN))
    })
    submit(older)
  }
  fill()
}

const undo = () => {
  const last = undoable.value.pop()
  if (!last) return
  if (last.decision !== 'skip') {
    decided.value.splice(decided.value.findIndex((d) => !d.submitted && d.item.file === last.item.file), 1)
  }
  queue.value.unshift(last.item)
}

const keys: Record<string, () => void> = {
  ArrowRight: () => decide('ban'),
  ArrowLeft: () => decide('allow'),
  ArrowDown: () => decide('skip'),
  h: () => decide('hide'),
  ArrowUp: undo,
}
const onKey = (event: KeyboardEvent) => {
  const action = keys[event.key]
  if (action && !(event.target instanceof HTMLInputElement)) {
    event.preventDefault()
    action()
  }
}
const onLeave = (event: BeforeUnloadEvent) => {
  if (open.value.length) event.preventDefault()
}

watch(feed, () => {
  generation++
  queue.value = []
  toAdd.value = []
  before.value = undefined
  exhausted.value = false
  fill()
})

onMounted(() => {
  window.addEventListener('keydown', onKey)
  window.addEventListener('beforeunload', onLeave)
  fill()
})
onUnmounted(() => {
  window.removeEventListener('keydown', onKey)
  window.removeEventListener('beforeunload', onLeave)
})

const mark = (right: boolean | undefined) => (right === undefined ? '' : right ? 'text-success' : 'text-error')
const tick = (right: boolean | undefined) => (right === undefined ? '' : right ? ' ✓' : ' ✗')
const signed = (value: number) => (value > 0 ? `+${value.toFixed(2)}` : value.toFixed(2))
</script>

<template>
  <v-container fluid>
    <div class="d-flex align-center ga-4 flex-wrap">
      <v-select v-model="feed" :items="feeds" label="Feed" density="compact" hide-details style="max-width: 220px" />
      <v-checkbox v-model="hideAsBan" label="count hide as ban" density="compact" hide-details />
      <span>← allow · → ban · h hide · ↓ skip · ↑ undo</span>
      <v-btn color="primary" :disabled="!open.length" @click="submit()">Confirm {{ open.length }} open decisions</v-btn>
      <span v-if="error" class="text-error">{{ error }}</span>
    </div>

    <v-alert :type="verdict.type" density="compact" class="my-2">{{ verdict.text }}</v-alert>

    <div class="d-flex ga-4 flex-wrap">
      <v-card class="pa-3 flex-grow-1">
        <div class="text-subtitle-1">
          Old rule: agreed {{ share(agreed(counted, oldRight)) }} · would ban {{ counts.old }}, you banned {{ counts.bans }}
        </div>
        <div class="text-subtitle-1">
          Model: agreed {{ share(agreed(counted, modelRight)) }} · would ban {{ counts.ban }}, hide {{ counts.hide }}, you banned {{ counts.bans }}
        </div>
        <div class="text-body-2">
          Added stickers (not counted): old rule {{ share(agreed(added, oldRight)) }}, model {{ share(agreed(added, modelRight)) }} ·
          near misses: old rule {{ share(agreed(picked('near_miss'), oldRight)) }}, model {{ share(agreed(picked('near_miss'), modelRight)) }} ·
          disagreements: old rule {{ share(agreed(picked('disagreement'), oldRight)) }}, model {{ share(agreed(picked('disagreement'), modelRight)) }} ·
          {{ counts.trained }} trained on (not counted) · hides (not counted): the model would have hidden {{ hides.hidden }} of {{ hides.of }}
          (hide output {{ hides.output }}, ban output's band {{ hides.band }})
        </div>
      </v-card>
      <v-card v-for="row in rows" :key="row.title" class="pa-3 flex-grow-1">
        <div class="text-body-2">What if the {{ row.title }} were different ({{ row.labels[0] }} · {{ row.labels[1] }}):</div>
        <div class="d-flex ga-1 mt-1">
          <div v-for="(cell, i) in row.cells" :key="i" :class="{ now: i === 2 }" class="cell">
            <div class="text-caption">{{ i === 2 ? `now ${row.now?.toFixed(2) ?? ''}` : signed(OFFSETS[i]! * STEP) }}</div>
            <div :class="{ 'text-success font-weight-bold': i === best(row.cells) }">{{ cell.wrong }} · {{ cell.missed }}</div>
          </div>
        </div>
      </v-card>
    </div>

    <div class="columns mt-4">
      <div v-for="decision in ['allow', 'ban'] as Decision[]" :key="decision" :style="{ order: decision === 'allow' ? 0 : 2 }">
        <h3 :class="decision === 'allow' ? 'text-success' : 'text-error'">
          {{ decision === 'allow' ? `← Allowed (${column('allow').length})` : `Banned (${column('ban').length}) →` }}
        </h3>
        <div v-for="(d, i) in column(decision).slice(0, SHOWN)" :key="`${d.item.file}-${column(decision).length - i}`" :class="{ submitted: d.submitted }" class="decided">
          <img :src="d.item.thumbnail" loading="lazy" width="80" height="80" />
          <div>
            <div>
              Old rule: <b :class="mark(oldRight(d))">{{ d.item.old ? (oldBans(d.item.old) ? 'ban' : 'allow') + tick(oldRight(d)) : 'no vector' }}</b>
              <span v-if="d.item.old?.bans[0] !== undefined" class="text-caption"> nearest ban {{ d.item.old.bans[0].toFixed(2) }}</span>
            </div>
            <div>
              Model: <b :class="mark(modelRight(d))">{{ says(d.item) ? says(d.item) + tick(modelRight(d)) : 'no score' }}</b>
              <span v-if="d.item.score !== null" class="text-caption"> score {{ d.item.score.toFixed(2) }}</span>
            </div>
            <div class="text-caption">
              <span v-if="d.decision === 'hide'">hidden · </span><span v-if="d.item.added">added · </span><span v-if="d.item.pick">{{ d.item.pick.replace('_', ' ') }} · </span><span v-if="d.item.trained_on">trained on · </span><span v-if="d.submitted">submitted</span>
            </div>
          </div>
        </div>
        <div v-if="column(decision).length > SHOWN" class="text-caption">+ {{ column(decision).length - SHOWN }} more</div>
      </div>

      <div style="order: 1">
        <h3>Undecided</h3>
        <div v-for="(item, i) in queue" :key="item.file" :class="{ highlighted: i === 0 }" class="undecided">
          <img :src="item.thumbnail" :width="i === 0 ? 256 : 80" :height="i === 0 ? 256 : 80" />
          <div>
            <div v-if="item.added" class="text-warning">added</div>
            <a :href="`https://t.me/addstickers/${item.set}`" target="_blank">{{ item.title ?? item.set }}</a>
            <div v-if="item.reason !== null" class="text-caption">{{ reasons[item.reason] }} {{ item.at }}</div>
            <div v-if="i === 0" class="text-caption font-italic">verdicts hidden until you decide</div>
          </div>
        </div>
        <div class="text-caption font-italic">
          {{ running ? 'loading next sticker…' : exhausted && !queue.length ? 'no more stickers' : '' }}
        </div>
      </div>
    </div>
  </v-container>
</template>

<style scoped>
.columns {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 16px;
}
.decided,
.undecided {
  display: flex;
  gap: 12px;
  padding: 8px;
  margin-bottom: 8px;
  border: 1px solid rgba(0, 0, 0, 0.12);
  border-radius: 8px;
}
.undecided.highlighted {
  flex-direction: column;
  outline: 3px solid rgb(var(--v-theme-primary));
}
.submitted {
  opacity: 0.5;
}
.cell {
  flex: 1;
  padding: 4px 8px;
  border: 1px solid rgba(0, 0, 0, 0.12);
  border-radius: 6px;
}
.cell.now {
  border-color: rgb(var(--v-theme-primary));
}
</style>
