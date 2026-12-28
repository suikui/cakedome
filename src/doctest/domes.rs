// A Dome for each Entity of the examples in the rustdoc, which take them in with `include!`.

include!("entities.rs");

use cakedome::prelude::*;

struct CustomersDome;

#[async_trait]
impl Dome for CustomersDome {
    type Entity = customers::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }
}

struct OrdersDome;

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }
}

struct OrderLinesDome;

#[async_trait]
impl Dome for OrderLinesDome {
    type Entity = order_lines::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }
}
