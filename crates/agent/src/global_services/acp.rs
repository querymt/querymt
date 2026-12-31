use super::{CallError, OperationError, ServiceRegistry};
use crate::acp::protocol::Error;
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionFactory, ExtensionId, InstallError, Method,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) struct ServicesExtension(ServiceRegistry);

impl ServicesExtension {
    pub(crate) fn factory(registry: ServiceRegistry) -> ExtensionFactory {
        Box::new(|_| Arc::new(Self(registry)))
    }

    async fn list(&self, _: CallCx<'_>, _: ListParams) -> Result<Value, Error> {
        Ok(json!({"services": self.0.list()}))
    }

    async fn call(&self, _: CallCx<'_>, params: CallParams) -> Result<Value, Error> {
        if params.service.is_empty() || params.operation.is_empty() {
            return Err(Error::invalid_params());
        }
        let service = self
            .0
            .resolve(&params.service, &params.operation, true)
            .map_err(wire_error)?;
        let output = service
            .call(&params.operation, params.input)
            .await
            .map_err(|error| wire_error(error.into()))?;
        Ok(json!({"output": output}))
    }
}

impl Extension for ServicesExtension {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("global-services")
    }

    fn install(self: Arc<Self>, builder: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        builder.method::<List, _, _>(&self, Self::list);
        builder.method::<Call, _, _>(&self, Self::call);
        Ok(())
    }
}

#[derive(Deserialize)]
struct ListParams {}

struct List;
impl Method for List {
    const NAME: &'static str = "querymt/services/list";
    type Params = ListParams;
    type Reply = Value;
}

#[derive(Deserialize)]
struct CallParams {
    service: String,
    operation: String,
    input: Value,
}

struct Call;
impl Method for Call {
    const NAME: &'static str = "querymt/services/call";
    type Params = CallParams;
    type Reply = Value;

    fn invalid_params(_: serde_json::Error) -> Error {
        Error::invalid_params()
    }
}

fn wire_error(error: CallError) -> Error {
    match error {
        CallError::UnknownService | CallError::Operation(OperationError::UnknownOperation) => {
            Error::invalid_params()
        }
        CallError::Operation(OperationError::Rejected(message)) => Error::new(-32602, message),
        CallError::Unavailable => Error::internal_error().data(json!({"reason": "unavailable"})),
        CallError::Operation(OperationError::Failed(message)) => {
            Error::new(-32603, message).data(json!({"reason": "failed"}))
        }
    }
}
