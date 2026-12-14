// HR content types — port of apps/web/src/content/types.ts.

/// A bulletin's own priority, not a packet's: `boss-content`'s
/// `BulletinPriority`, whose Rust twin car 2b-1 of design 67f17da0 read
/// back through one list. The type derives from this list for the same
/// reason here (car 2b-2a, 2026-12-07): a union of quoted words is the
/// shape `priority-is-read-through-its-reader` refuses as a rank table,
/// and a bulletin's `urgent` ranks no packet.
const BULLETIN_PRIORITIES = ['normal', 'pinned', 'urgent'] as const;
export type BulletinPriority = (typeof BULLETIN_PRIORITIES)[number];

export type Audience = {
  all?: boolean;
  departments?: ReadonlyArray<string>;
  roles?: ReadonlyArray<string>;
};

export type Bulletin = {
  id: string;
  title: string;
  body: string;
  actor_id: string;
  posted_on: string;
  expires_on: string | null;
  priority: BulletinPriority;
  audience: Audience;
  created_at: string;
  updated_at: string;
  dismissed_by_viewer: boolean;
};

export type ManualSection = {
  id: string;
  slug: string;
  parent_slug: string | null;
  title: string;
  body: string;
  sort_order: number;
  audience: Audience;
  current_version: number;
  published: boolean;
  created_at: string;
  updated_at: string;
};

/** Navigation names unfinished work without receiving its draft body. */
export type ManualIndexEntry = Pick<ManualSection,
  'id' | 'slug' | 'parent_slug' | 'title' | 'sort_order' | 'published'
> & Readonly<{
  owner_station?: string | null;
  authoring_job_id?: string | null;
}>;
