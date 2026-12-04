import { createRouter, createWebHistory, RouterView } from 'vue-router'
import TriageView from '@/views/TriageView.vue'
import PreviewView from '@/views/PreviewView.vue'
import TagCheckView from '@/views/TagCheckView.vue'
import BanSetView from '@/views/BanSetView.vue'
import BanSimilarView from '@/views/BanSimilarView.vue'
import BannedStickersView from '@/views/BannedStickersView.vue'

const router = createRouter({
  history: createWebHistory(import.meta.env.BASE_URL),
  routes: [
    {
      path: '/',
      name: 'triage',
      component: TriageView,
    },
    {
      path: '/model-preview',
      name: 'modelPreview',
      component: PreviewView,
    },
    {
      path: '/tag-check',
      name: 'tagCheck',
      component: TagCheckView,
    },
    {
      path: '/banned-stickers',
      name: 'bannedStickers',
      component: BannedStickersView,
    },
    {
      path: '/bans',
      name: 'bans',
      component: RouterView,
      children: [
        {
          path: 'set/:setId',
          component: BanSetView,
          name: 'banSetView',
          children: [
            {
              path: 'sticker/:stickerId/similar',
              component: BanSimilarView,
              name: 'banSimilarView',
            },
          ],
        },
      ],
    },
  ],
})

export default router
