## User

{{ user.name }} (`{{ user.id }}`)
{% match organizations %}{% when Some with (organizations) %}
## Organizations

{% for organization in organizations %}- {{ organization.name }} (`{{ organization.id }}`){% if last_organization == Some(&organization.id) %} — current{% endif %}
{% else %}No joined organizations.
{% endfor %}{% when None %}{% if let Some(last_organization) = last_organization %}
## Organization

Last used: `{{ last_organization }}`
{% endif %}{% endmatch %}