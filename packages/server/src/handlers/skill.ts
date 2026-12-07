import { Skill } from "@opencode/core/skill"
import { FileNotFoundError, SkillLoadError, SkillNotFoundError } from "@opencode/protocol/errors"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { awaitPlugins, response } from "../location"

// Skills are registered by plugins (packages/core/src/plugin/skill.ts adds the
// builtin opencode and report skills), so a cold location must wait for
// activation before it can answer. That ordering is also what keeps the managed
// policy effective: the policy plugin removes skills that `skill.use` denies
// (packages/core/src/config/plugin/policy.ts), so answering before it has run
// would list a denied skill — and, worse, serve its content. The wait orders the
// answer after activation; it cannot cover a policy plugin that fails to load at
// all, which disables managed policy for every endpoint alike. That puts both
// skill.list and skill.file in the documented wait set next to model, provider,
// generate, voice and websearch.
export const SkillHandler = HttpApiBuilder.group(Api, "server.skill", (handlers) =>
  handlers
    .handle("skill.list", () =>
      Effect.gen(function* () {
        yield* awaitPlugins
        return yield* response(Skill.Service.use((skill) => skill.list()))
      }),
    )
    .handle("skill.file", (ctx) =>
      Effect.gen(function* () {
        yield* awaitPlugins
        const skills = yield* Skill.Service
        // The path after /api/experimental/skill/<id>/file/.
        const raw = new URL(ctx.request.url, "http://localhost").pathname.split("/").slice(6).join("/")
        const notFound = new FileNotFoundError({ path: raw, message: `File not found: ${raw}` })
        const file = yield* Effect.try({
          try: () => Skill.parseFilePath(decodeURIComponent(raw)),
          catch: () => notFound,
        })
        if (!file) return yield* notFound
        return yield* skills.read(ctx.params.skillID, file).pipe(
          Effect.catchTags({
            "Skill.NotFoundError": (error) =>
              Effect.fail(
                new SkillNotFoundError({ skill: ctx.params.skillID, message: `Skill not found: ${error.skill}` }),
              ),
            "Skill.FileNotFoundError": (error) =>
              Effect.fail(new FileNotFoundError({ path: error.file, message: `File not found: ${error.file}` })),
            "Skill.LoadError": (error) =>
              Effect.fail(new SkillLoadError({ skill: ctx.params.skillID, message: error.message })),
          }),
        )
      }),
    ),
)
