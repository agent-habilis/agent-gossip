import { notFound } from 'next/navigation'
import { importPage } from 'nextra/pages'

import { getPosts, postHref } from '@/components/blog'
import { SideNav, SiteFooter, SiteNav } from '@/components/Shell'

type Props = { params: Promise<{ slug?: string[] }> }

export async function generateStaticParams() {
  const posts = await getPosts()
  return [{ slug: [] }, ...posts.map(({ slug }) => ({ slug: [slug] }))]
}

// /blog/ itself shows the latest post: a static export has no redirects, and
// the nav links straight to the post anyway.
async function resolve(props: Props) {
  const { slug = [] } = await props.params
  const posts = await getPosts()
  const index = slug.length ? posts.findIndex((post) => post.slug === slug[0]) : 0
  // An unknown post is a 404; an empty /blog/ with no posts yet renders empty.
  if (index === -1) notFound()
  return { posts, index, post: posts[index] }
}

export async function generateMetadata(props: Props) {
  const { post } = await resolve(props)
  return { title: post?.title }
}

export default async function BlogPage(props: Props) {
  const { posts, index, post } = await resolve(props)
  if (!post) {
    return (
      <div className="site">
        <SiteNav />
        <main id="main" className="bento" tabIndex={-1}>
          <section className="card span-12 empty-card" aria-labelledby="h-blog">
            <img src="/logo/mark.svg" alt="" width={152} height={128} />
            <h1 className="h1" id="h-blog">
              Blog
            </h1>
            <p className="quiet">No posts yet.</p>
            <div className="row row--wrap">
              <a className="btn btn--primary btn--lg" href="/">
                Home
              </a>
              <a className="btn btn--lg" href="/docs/">
                Docs
              </a>
            </div>
          </section>
        </main>
        <SiteFooter />
      </div>
    )
  }
  const { default: MDXContent } = await importPage(['blog', post.slug])
  const newer = posts[index - 1]
  const older = posts[index + 1]

  const items = posts.map((item) => ({ href: postHref(item.slug), label: item.title, current: item.slug === post.slug }))

  return (
    <div className="site">
      <SiteNav items={items} />

      <div className="docs">
        <SideNav title="Blog" items={items} />

        <main id="main" className="article" tabIndex={-1}>
          <article>
            <h1>{post.title}</h1>
            <p className="quiet">
              <time dateTime={post.date}>{post.date}</time>
            </p>
            <MDXContent {...props} />
          </article>

          <nav className="pager" aria-label="Posts">
            {older ? (
              <a className="btn btn--lg" href={postHref(older.slug)}>
                <span className="i i-arrow-left" aria-hidden="true" />
                {older.title}
              </a>
            ) : (
              <span />
            )}
            {newer && (
              <a className="btn btn--primary btn--lg" href={postHref(newer.slug)}>
                {newer.title}
                <span className="i i-arrow-right" aria-hidden="true" />
              </a>
            )}
          </nav>
        </main>
      </div>

      <SiteFooter />
    </div>
  )
}
