import assert from "node:assert/strict";
import test from "node:test";

import {
  parseLatestPosts,
  remoteForumSidebarLoadingState,
  remoteForumSidebarScopeKey,
} from "../src/components/forum/remote-forum-sidebar.js";

test("latest forum posts require a bound, descending server response", () => {
  const posts = parseLatestPosts(
    {
      content_id: "server.forum",
      action: "forum.latest_posts",
      data: {
        posts: [
          {
            post_id: "f".repeat(32),
            thread_id: "e".repeat(32),
            board_id: "d".repeat(32),
            thread_title: "最新主题",
            author_member_id: "c".repeat(32),
            author_display_name: "小满",
            author_role_id: "member",
            author_role_label: "成员",
            body_excerpt: "真实服务器返回的帖子摘要",
            created_at_unix_ms: 200,
          },
          {
            post_id: "b".repeat(32),
            thread_id: "a".repeat(32),
            board_id: "d".repeat(32),
            thread_title: "较早主题",
            author_member_id: "c".repeat(32),
            author_display_name: "小满",
            author_role_id: "member",
            author_role_label: "成员",
            body_excerpt: "较早的帖子摘要",
            created_at_unix_ms: 100,
          },
        ],
      },
    },
    "forum.latest_posts",
  );
  assert.equal(posts.length, 2);
  assert.equal(posts[0]?.thread_title, "最新主题");

  assert.throws(() =>
    parseLatestPosts(
      {
        content_id: "server.forum",
        action: "forum.latest_posts",
        data: { posts: [...posts].reverse() },
      },
      "forum.latest_posts",
    ),
  );
});

test("latest forum sidebar remounts per workspace and loading starts empty", () => {
  assert.notEqual(
    remoteForumSidebarScopeKey("workspace-a"),
    remoteForumSidebarScopeKey("workspace-b"),
  );
  assert.deepEqual(remoteForumSidebarLoadingState(), {
    phase: "loading",
    posts: [],
  });
});
