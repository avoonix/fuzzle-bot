<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'

interface Item {
  file: string
  sticker: string
  set: string
  title?: string
  banned: boolean
  score?: number
  thumbnail: string
}

interface Neighbour {
  file: string
  thumbnail?: string
  similarity: number
}

type Source = 'ordered' | 'random' | 'would-ban' | 'clip-vs-classifier'
type Decision = 'ban' | 'allow'

const sources: { title: string; value: Source }[] = [
  { title: 'Queue, ordered', value: 'ordered' },
  { title: 'Queue, random', value: 'random' },
  { title: 'Would ban (blind)', value: 'would-ban' },
  { title: 'CLIP vs classifier (blind)', value: 'clip-vs-classifier' },
]
const source = ref<Source>('ordered')
const row = ref<Item[]>([])
const history = ref<{ item: Item; decision: Decision | 'skip' }[]>([])
const neighbours = ref<{ ban?: Neighbour; allowed?: Neighbour }>({})
const result = ref<string>()
const error = ref<string>()

const current = computed(() => row.value[0])
const decided = (decision: Decision) => history.value.filter((h) => h.decision === decision).map((h) => h.item)
const blind = computed(() => source.value === 'would-ban' || source.value === 'clip-vs-classifier')

const request = async (url: string, init?: RequestInit) => {
  const response = await fetch(url, init)
  if (!response.ok) {
    error.value = `${url}: ${response.status} ${await response.text()}`
    throw new Error(error.value)
  }
  return response
}

const load = async () => {
  if (history.value.some((h) => h.decision !== 'skip') && !confirm('Throw away the decisions of this batch?')) {
    return false
  }
  error.value = undefined
  history.value = []
  row.value = await (await request(`/api/triage?source=${source.value}`)).json()
  return true
}

const decide = (decision: Decision | 'skip') => {
  const item = row.value.shift()
  if (item) {
    history.value.push({ item, decision })
  }
}

const undo = () => {
  const last = history.value.pop()
  if (last) {
    row.value.unshift(last.item)
  }
}

const nearest = async (item: Item) => {
  const exclude = [...row.value, ...history.value.map((h) => h.item)].map((i) => i.file)
  const found: Item[] = await (
    await request(`/api/triage/${item.file}/nearest`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ exclude }),
    })
  ).json()
  row.value.splice(1, 0, ...found)
}

const submit = async () => {
  const decisions = history.value.filter((h) => h.decision !== 'skip').map((h) => [h.item.file, h.decision])
  await request('/api/triage/confirm', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ decisions }),
  })
  const bans = decided('ban').length
  if (source.value === 'clip-vs-classifier') {
    // an item the old rule banned is CLIP's call, any other the classifier's
    const agreed = history.value.filter((h) => h.decision !== 'skip')
    const clip = agreed.filter((h) => (h.decision === 'ban') === h.item.banned).length
    result.value = `agreed with CLIP ${clip} times, with the classifier ${agreed.length - clip} times`
  } else {
    result.value = blind.value ? `agreed with ${bans} of ${decisions.length} would-be bans` : `confirmed ${decisions.length} decisions`
  }
  history.value = []
  await load()
}

const keys: Record<string, () => void> = {
  ArrowRight: () => decide('ban'),
  ArrowLeft: () => decide('allow'),
  ArrowDown: () => decide('skip'),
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
  if (history.value.some((h) => h.decision !== 'skip')) {
    event.preventDefault()
  }
}

watch(current, async (item) => {
  neighbours.value = {}
  if (item) {
    neighbours.value = await (await request(`/api/triage/${item.file}/neighbours`)).json()
  }
})
let reverting = false
watch(source, async (_, before) => {
  if (reverting) {
    reverting = false
  } else if (!(await load())) {
    reverting = true
    source.value = before
  }
})

onMounted(() => {
  window.addEventListener('keydown', onKey)
  window.addEventListener('beforeunload', onLeave)
  load()
})
onUnmounted(() => {
  window.removeEventListener('keydown', onKey)
  window.removeEventListener('beforeunload', onLeave)
})
</script>

<template>
  <v-container fluid>
    <div class="d-flex align-center ga-4">
      <v-select v-model="source" :items="sources" label="Source" density="compact" style="max-width: 260px" />
      <span>← allow · → ban · ↓ skip · ↑ undo</span>
      <v-btn color="primary" :disabled="!history.some((h) => h.decision !== 'skip')" @click="submit">Confirm</v-btn>
      <span v-if="result">{{ result }}</span>
      <span v-if="error" class="text-error">{{ error }}</span>
    </div>

    <div class="d-flex flex-wrap ga-2 my-2">
      <div v-for="(item, i) in row" :key="item.file" :class="{ highlighted: i === 0 }" class="text-center">
        <img :src="item.thumbnail" loading="lazy" width="96" height="96" />
        <div><v-btn size="x-small" variant="text" @click="nearest(item)">nearest 10</v-btn></div>
      </div>
    </div>

    <div v-if="current" class="d-flex ga-6 my-4">
      <div>
        <img :src="current.thumbnail" width="384" height="384" />
        <div>
          <router-link :to="{ name: 'banSetView', params: { setId: current.set } }">{{ current.title ?? current.set }}</router-link>
          <span v-if="current.banned && !blind"> · auto-banned</span>
          <span v-if="!blind && current.score !== undefined && current.score !== null"> · score {{ current.score.toFixed(3) }}</span>
        </div>
      </div>
      <div>
        <div>nearest human ban</div>
        <img v-if="neighbours.ban?.thumbnail" :src="neighbours.ban.thumbnail" width="192" height="192" />
        <div>{{ neighbours.ban ? neighbours.ban.similarity.toFixed(3) : 'none nearby' }}</div>
      </div>
      <div>
        <div>nearest allowed</div>
        <img v-if="neighbours.allowed?.thumbnail" :src="neighbours.allowed.thumbnail" width="192" height="192" />
        <div>{{ neighbours.allowed ? neighbours.allowed.similarity.toFixed(3) : 'none nearby' }}</div>
      </div>
    </div>

    <div class="d-flex justify-space-between">
      <div>
        <h3>Allowed</h3>
        <div class="d-flex flex-wrap ga-1">
          <div v-for="item in decided('allow')" :key="item.file">
            <img :src="item.thumbnail" loading="lazy" width="64" height="64" />
            <div><v-btn size="x-small" variant="text" @click="nearest(item)">nearest 10</v-btn></div>
          </div>
        </div>
      </div>
      <div>
        <h3>Banned</h3>
        <div class="d-flex flex-wrap ga-1">
          <div v-for="item in decided('ban')" :key="item.file">
            <img :src="item.thumbnail" loading="lazy" width="64" height="64" />
            <div><v-btn size="x-small" variant="text" @click="nearest(item)">nearest 10</v-btn></div>
          </div>
        </div>
      </div>
    </div>
  </v-container>
</template>

<style scoped>
.highlighted {
  outline: 3px solid rgb(var(--v-theme-primary));
}
</style>
