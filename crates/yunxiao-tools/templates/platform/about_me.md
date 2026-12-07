## User
{{ user.name }} (`{{ user.id }}`)

{% match organizations -%}
{%- when Some with (organizations) -%}
## Organizations
{% for org in organizations %}
- {{ org.name }} (`{{ org.id }}`){% if last_organization == Some(&org.id) %} [Current]{% endif %}
{%- else %}
No joined organizations.
{%- endfor %}
{%- when None -%}
{%- if let Some(last_org_id) = last_organization -%}
## Organization
Last active ID: `{{ last_org_id }}`
{%- endif %}
{%- endmatch %}
