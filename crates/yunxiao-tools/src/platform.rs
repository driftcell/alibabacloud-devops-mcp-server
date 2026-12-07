use askama::Template;
use schemars::JsonSchema;
use serde::Serialize;
use yunxiao_client::{ApiContext, ClientError, YunxiaoClient};

use crate::RenderMarkdown;

#[derive(Clone)]
pub struct PlatformTools {
    client: YunxiaoClient,
}

impl PlatformTools {
    pub fn new(client: YunxiaoClient) -> Self {
        Self { client }
    }

    pub async fn about_me(&self, context: &ApiContext) -> Result<AboutMe, ClientError> {
        let user = self.client.current_user(context).await?;
        let organizations = if context.site().is_central() {
            Some(
                self.client
                    .list_organizations(context)
                    .await?
                    .into_iter()
                    .map(|organization| OrganizationSummary {
                        id: organization.id,
                        name: organization.name,
                    })
                    .collect(),
            )
        } else {
            None
        };

        Ok(AboutMe {
            user: UserSummary { id: user.id, name: user.name },
            last_organization: user.last_organization,
            organizations,
        })
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AboutMe {
    pub user: UserSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_organization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizations: Option<Vec<OrganizationSummary>>,
}

impl RenderMarkdown for AboutMe {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        AboutMeTemplate {
            user: &self.user,
            last_organization: self.last_organization.as_ref(),
            organizations: self.organizations.as_deref(),
        }
        .render()
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct UserSummary {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct OrganizationSummary {
    pub id: String,
    pub name: String,
}

#[derive(Template)]
#[template(path = "platform/about_me.md")]
struct AboutMeTemplate<'a> {
    user: &'a UserSummary,
    last_organization: Option<&'a String>,
    organizations: Option<&'a [OrganizationSummary]>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn about_me(organizations: Option<Vec<OrganizationSummary>>) -> AboutMe {
        AboutMe {
            user: UserSummary { id: "user-id".into(), name: "Example User".into() },
            last_organization: Some("org-a".into()),
            organizations,
        }
    }

    #[test]
    fn renders_all_organizations_and_marks_the_last_used_one() {
        let about_me = about_me(Some(vec![
            OrganizationSummary { id: "org-a".into(), name: "Organization A".into() },
            OrganizationSummary { id: "org-b".into(), name: "Organization B".into() },
        ]));
        let markdown = about_me.render_markdown().expect("render template");

        assert_eq!(
            markdown,
            "## User\nExample User (`user-id`)\n\n## Organizations\n\n- Organization A (`org-a`) [Current]\n- Organization B (`org-b`)"
        );
    }

    #[test]
    fn renders_an_empty_central_organization_list() {
        let markdown = about_me(Some(Vec::new())).render_markdown().expect("render template");
        assert_eq!(
            markdown,
            "## User\nExample User (`user-id`)\n\n## Organizations\n\nNo joined organizations."
        );
    }

    #[test]
    fn region_output_does_not_claim_the_organization_list_is_empty() {
        let markdown = about_me(None).render_markdown().expect("render template");
        assert_eq!(
            markdown,
            "## User\nExample User (`user-id`)\n\n## Organization\nLast active ID: `org-a`"
        );
    }
}
