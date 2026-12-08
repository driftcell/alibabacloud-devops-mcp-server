## Upstream Tools (`{{ results.catalog_version }}` · {{ results.matches.len() }}/{{ results.total_tools }})
{%- if results.matches.is_empty() %}

No matching tools. Try broader keywords or English/Chinese terms.
{%- else %}

```ts
declare const tools: {
{%- for tool in results.matches %}
{%- if !loop.first %}
{% endif %}
{%- if let Some(declaration) = tool.declaration %}
{{ declaration }}
{%- else %}
  // tool: {{ tool.name }}{% if !tool.description.is_empty() %} — {{ tool.description }}{% endif %}
{%- endif %}
{%- endfor %}
};
```
{%- endif %}
