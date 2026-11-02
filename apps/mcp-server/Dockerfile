# MCP server (BL-009). Build from the repository root, because the server
# compiles in packages/rule-schema's validator:
#   docker build -f apps/mcp-server/Dockerfile -t migration-mcp .
FROM node:20-bookworm-slim AS build
WORKDIR /src
COPY apps/mcp-server/package.json apps/mcp-server/package-lock.json apps/mcp-server/
RUN cd apps/mcp-server && npm ci
COPY packages/rule-schema/src packages/rule-schema/src
COPY packages/rule-schema/schema packages/rule-schema/schema
COPY packages/rule-schema/package.json packages/rule-schema/package.json
COPY apps/mcp-server/tsconfig.json apps/mcp-server/
COPY apps/mcp-server/src apps/mcp-server/src
COPY apps/mcp-server/test apps/mcp-server/test
RUN cd apps/mcp-server && npm run build && npm prune --omit=dev

FROM node:20-bookworm-slim AS runtime
ENV NODE_ENV=production
WORKDIR /app
COPY --from=build /src/apps/mcp-server/package.json ./package.json
COPY --from=build /src/apps/mcp-server/node_modules ./node_modules
COPY --from=build /src/apps/mcp-server/dist ./dist
USER node
EXPOSE 8765
ENV MIGRATION_MCP_HOST=0.0.0.0 MIGRATION_MCP_PORT=8765
HEALTHCHECK --interval=30s --timeout=5s --retries=3 \
    CMD node -e "fetch('http://127.0.0.1:8765/healthz').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"
ENTRYPOINT ["node", "dist/apps/mcp-server/src/index.js"]
CMD ["--transport", "http"]
