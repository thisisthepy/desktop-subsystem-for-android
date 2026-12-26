//! What a guest's radio HAL and the host say to each other, as the messages of the control
//! channel.

use dsx_protocol::control::{self, envelope::Body};

use super::{Cellular, ModemState, Pdu, Registration, SendFailure, Sim, Technology, ToGuest};

impl Sim {
    fn to_control(self) -> control::CellularSim {
        match self {
            Sim::Unknown => control::CellularSim::Unknown,
            Sim::Absent => control::CellularSim::Absent,
            Sim::Locked => control::CellularSim::Locked,
            Sim::Ready => control::CellularSim::Ready,
        }
    }
}

impl Registration {
    fn to_control(self) -> control::CellularRegistration {
        match self {
            Registration::None => control::CellularRegistration::None,
            Registration::Searching => control::CellularRegistration::Searching,
            Registration::Denied => control::CellularRegistration::Denied,
            Registration::Home => control::CellularRegistration::Home,
            Registration::Roaming => control::CellularRegistration::Roaming,
        }
    }
}

impl Technology {
    fn to_control(self) -> control::CellularTechnology {
        match self {
            Technology::Unknown => control::CellularTechnology::Unknown,
            Technology::Gsm => control::CellularTechnology::Gsm,
            Technology::Umts => control::CellularTechnology::Umts,
            Technology::Lte => control::CellularTechnology::Lte,
            Technology::Nr => control::CellularTechnology::Nr,
        }
    }
}

impl ModemState {
    fn to_control(&self) -> control::HostCellular {
        control::HostCellular {
            sim: self.sim.to_control() as i32,
            registration: self.registration.to_control() as i32,
            technology: self.technology.to_control() as i32,
            network: self.operator.clone(),
            network_name: self.operator_name.clone(),
            has_signal: self.signal.is_some(),
            signal: self.signal.map_or(0, u32::from),
            sim_id: self.sim_id.reveal().into(),
            subscriber: self.subscriber.reveal().into(),
            number: self.number.reveal().into(),
            device_id: self.device_id.reveal().into(),
        }
    }
}

impl ToGuest {
    /// The control message that carries it to the guest.
    pub fn to_control(&self) -> Body {
        match self {
            ToGuest::State(state) => Body::HostCellular(state.to_control()),
            ToGuest::Received { id, pdu } => Body::CellularReceived(control::CellularReceived {
                id: *id,
                pdu: pdu.bytes().to_vec(),
            }),
            ToGuest::Sent { id, result } => {
                let cause = match result {
                    Err(SendFailure::Failed(cause)) => *cause,
                    _ => None,
                };
                let outcome = match result {
                    Ok(_) => control::CellularOutcome::Sent,
                    Err(SendFailure::Refused) => control::CellularOutcome::Refused,
                    Err(SendFailure::NoService) => control::CellularOutcome::NoService,
                    Err(SendFailure::Malformed) => control::CellularOutcome::Malformed,
                    Err(SendFailure::Failed(_)) => control::CellularOutcome::Failed,
                };
                Body::CellularSent(control::CellularSent {
                    id: *id,
                    outcome: outcome as i32,
                    reference: result.map_or(0, u32::from),
                    has_cause: cause.is_some(),
                    cause: cause.unwrap_or(0),
                })
            }
        }
    }
}

/// Whether a message is one only the host sends.
pub fn is_host_message(body: &Body) -> bool {
    matches!(
        body,
        Body::HostCellular(_) | Body::CellularReceived(_) | Body::CellularSent(_)
    )
}

impl Cellular {
    /// Takes a message of the guest's radio HAL. Whether it was one.
    pub fn heard(&self, body: &Body) -> bool {
        match body {
            Body::CellularListening(it) if it.listening => self.guest_listens(),
            Body::CellularListening(_) => self.guest_stopped_listening(),
            Body::CellularAcknowledge(it) => self.acknowledge(it.id, it.has_it),
            Body::CellularRoom(_) => self.guest_has_room(),
            Body::CellularSend(it) => match Pdu::new(it.pdu.clone()) {
                Ok(pdu) => self.send(it.id, pdu),
                Err(_) => self.refuse(it.id),
            },
            _ => return false,
        }
        true
    }
}
