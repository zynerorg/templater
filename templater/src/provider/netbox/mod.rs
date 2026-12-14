use std::borrow::Cow;

use anyhow::Result;
use clap::Args;
use data::{
    List,
    ip_address::IpAddress,
    prefix::{Prefix, Scope},
    site::Site,
    tenant::Tenant,
};
use log::{debug, info};
use reqwest::{
    Url,
    blocking::Client,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::de::DeserializeOwned;
use serde_derive::{Deserialize, Serialize};

use super::Provider;
use crate::data::AddressMain;

mod data;

fn version() -> &'static str {
    match option_env!("TEMPLATER_VERSION") {
        Some(version) if !version.is_empty() => version,
        _ => env!("CARGO_PKG_VERSION"),
    }
}

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize, Args)]
#[serde(deny_unknown_fields)]
pub struct Netbox {
    /// Netbox API endpoint
    #[arg(long, env("NETBOX_ENDPOINT"))]
    pub endpoint: String,
    /// Netbox API key
    #[arg(long, env("NETBOX_ID"))]
    pub key: Option<String>,
    /// Netbox API token
    #[arg(long, env("NETBOX_TOKEN"))]
    pub token: String,
}

impl Provider for Netbox {
    fn provide(self) -> Result<Vec<AddressMain>> {
        NetboxClient::new(self.endpoint, self.key.as_deref(), &self.token)?.fetch_addresses()
    }
}

struct NetboxClient {
    client: Client,
    base_address: String,
}

impl NetboxClient {
    fn new(base_address: String, key: Option<&str>, token: &str) -> Result<Self> {
        let mut headers = HeaderMap::new();

        // If key field exists use token v2, otherwise use v1
        let mut auth: HeaderValue = if let Some(key) = key {
            debug!("Using netbox v2 API token");
            HeaderValue::from_str(&format!("Bearer nbt_{key}.{token}"))?
        } else {
            debug!("Using netbox v1 API token");
            HeaderValue::from_str(&format!("Token {token}"))?
        };

        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);

        let client = Client::builder()
            .user_agent(format!("{}/{}", env!("CARGO_PKG_NAME"), version()))
            .default_headers(headers)
            .build()?;

        Ok(Self {
            client,
            base_address,
        })
    }

    fn get_list<T: DeserializeOwned>(
        &self,
        variant: &str,
        query: Option<&[(&str, &str)]>,
    ) -> Result<Vec<T>> {
        debug!("Getting {variant}");
        let mut builder = self
            .client
            .get(format!("{}/{}/", self.base_address, variant))
            .query(&[("format", "json")]);
        if let Some(query) = query {
            builder = builder.query(&query);
        }

        let response: List<T> = builder.send()?.error_for_status()?.json()?;
        let mut results = response.results;

        if let Some(next) = response.next {
            debug!("Pagination detected, running request again");
            let url = Url::parse(&next)?;
            let query: Vec<(Cow<'_, str>, Cow<'_, str>)> = url.query_pairs().collect();
            let query: Vec<(&str, &str)> = query
                .iter()
                .map(|(k, v)| (k.as_ref(), v.as_ref()))
                .collect();
            let response_i: Vec<T> = self.get_list(variant, Some(&query))?;
            results.extend(response_i);
        }
        Ok(results)
    }

    fn fetch_addresses(&self) -> Result<Vec<AddressMain>> {
        info!("Fetching netbox addresses");
        let addresses: Vec<IpAddress> = self.get_list("ipam/ip-addresses", None)?;
        let addresses = self.populate(addresses)?;
        Ok(addresses.into_iter().map(Into::into).collect())
    }

    fn populate(&self, mut addresses: Vec<IpAddress>) -> Result<Vec<IpAddress>> {
        info!("Populating netbox addresses with useful data");
        let prefixes: Vec<Prefix> =
            self.get_list("ipam/prefixes", Some(&[("ordering", "prefix")]))?;

        let tenants: Vec<Tenant> = self.get_list("tenancy/tenants", None)?;
        let sites: Vec<Site> = self.get_list("dcim/sites", None)?;

        for address in &mut addresses {
            let mut scope = None;
            let mut vlan = None;
            let mut address_prefix = None;
            for prefix in &prefixes {
                if prefix.prefix.contains(&address.address.addr()) {
                    if let Some(scope_i) = &prefix.scope {
                        scope = Some(scope_i);
                    }
                    if let Some(vlan_i) = &prefix.vlan {
                        vlan = Some(vlan_i);
                    }
                    if address_prefix.is_none() {
                        address_prefix = Some(&prefix.prefix);
                    }
                }
            }

            address.scope = scope.cloned();
            address.vlan = vlan.cloned();
            address.prefix = address_prefix.copied();

            if let Some(tenant) = &address.tenant
                && let Some(other) = tenants.iter().find(|t| tenant.id == t.id)
            {
                address.full_tenant = Some(other.clone());
            }
            if let Some(Scope::Site(site)) = &address.scope
                && let Some(other) = sites.iter().find(|s| site.id == s.id)
            {
                address.full_site = Some(other.clone());
            }
        }

        Ok(addresses)
    }
}
