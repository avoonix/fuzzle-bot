import { createRouter, createWebHistory } from 'vue-router'
import FeedView from '@/views/FeedView.vue'
import PreviewView from '@/views/PreviewView.vue'
import TagFeedView from '@/views/TagFeedView.vue'

const router = createRouter({
  history: createWebHistory(import.meta.env.BASE_URL),
  routes: [
    {
      path: '/',
      name: 'feed',
      component: FeedView,
    },
    {
      path: '/model-preview',
      name: 'modelPreview',
      component: PreviewView,
    },
    {
      path: '/tag-feed',
      name: 'tagFeed',
      component: TagFeedView,
    },
  ],
})

export default router
