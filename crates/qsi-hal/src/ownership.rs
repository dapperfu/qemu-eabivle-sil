// e200 fork only. Not an upstream QEMU file.

//! Resource ownership and contention.
//!
//! Before the laboratory drives a net it claims it. A claim is on the
//! physical net ([`Signal::physical`]), so a pad, its net and the
//! connector pins on that net are one resource: whoever holds one holds
//! them all, and another owner's claim is refused with
//! [`HalError::Contended`].
//!
//! Dropping a [`Pin`] gives the claim back at once. A drop cannot talk to
//! the target, so if the pin was still driven its signal is queued; the
//! backend sends the electrical release before its next operation
//! ([`ResourceTable::take_released`]).
//!
//! ```
//! use qsi_hal::{EndpointKind, HalError, NetName, ResourceTable, Signal, SignalName};
//!
//! let on_pa3 = |name: SignalName, endpoint: &str| Signal {
//!     name, endpoint: endpoint.into(), kind: EndpointKind::Net,
//!     net: Some(NetName("PA3".into())), pad: None, lqfp: None, ball: None,
//!     connectors: vec![], drivable: true,
//! };
//! let table = ResourceTable::new();
//! let i2c = table.owner("i2c0");
//! let gpio = table.owner("gpio-test");
//!
//! let pin = table.claim(&i2c, on_pa3(SignalName::Net("PA3".into()), "net:PA3")).unwrap();
//! // The connector pin on the same net is the same resource.
//! let alias = on_pa3(SignalName::Connector("J1-2".into()), "J1-2");
//! assert!(matches!(table.claim(&gpio, alias.clone()), Err(HalError::Contended { .. })));
//! drop(pin);
//! assert!(table.claim(&gpio, alias).is_ok());
//! ```

use crate::error::HalError;
use crate::ids::{PhysicalKey, Signal};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// One user of laboratory resources (a test step, a bus controller).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Owner {
    id: u64,
    label: String,
}

impl Owner {
    /// The label given at creation.
    ///
    /// ```
    /// let table = qsi_hal::ResourceTable::new();
    /// assert_eq!(table.owner("spi1").label(), "spi1");
    /// ```
    pub fn label(&self) -> &str {
        &self.label
    }
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.label, self.id)
    }
}

#[derive(Debug, Default)]
struct Inner {
    next_owner: u64,
    held: BTreeMap<PhysicalKey, Owner>,
    released: Vec<Signal>,
}

/// The claims of one backend.
#[derive(Clone, Debug, Default)]
pub struct ResourceTable {
    inner: Arc<Mutex<Inner>>,
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    // A panic while holding the lock leaves the map consistent (every
    // update is a single insert or remove), so keep using it.
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ResourceTable {
    /// An empty table.
    ///
    /// ```
    /// assert!(qsi_hal::ResourceTable::new().held().is_empty());
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// A new owner, distinct from every other owner of this table even
    /// when the labels are equal.
    ///
    /// ```
    /// let table = qsi_hal::ResourceTable::new();
    /// assert_ne!(table.owner("x"), table.owner("x"));
    /// ```
    pub fn owner(&self, label: &str) -> Owner {
        let mut inner = lock(&self.inner);
        inner.next_owner += 1;
        Owner {
            id: inner.next_owner,
            label: label.to_string(),
        }
    }

    /// Claim the physical net of `signal` for `owner`.
    ///
    /// # Errors
    ///
    /// [`HalError::NotDrivable`] when the signal cannot be driven, and
    /// [`HalError::Contended`] when any owner, `owner` included, already
    /// holds the net.
    ///
    /// ```
    /// use qsi_hal::{EndpointKind, ResourceTable, Signal, SignalName};
    /// let led = Signal {
    ///     name: SignalName::Led("D7".into()), endpoint: "led:D7".into(),
    ///     kind: EndpointKind::Led, net: None, pad: None, lqfp: None, ball: None,
    ///     connectors: vec![], drivable: false,
    /// };
    /// let table = ResourceTable::new();
    /// assert!(table.claim(&table.owner("t"), led).is_err());
    /// ```
    pub fn claim(&self, owner: &Owner, signal: Signal) -> Result<Pin, HalError> {
        if !signal.drivable {
            return Err(HalError::NotDrivable {
                signal: signal.to_string(),
                reason: "the target does not take drives on this endpoint".into(),
            });
        }
        let key = signal.physical();
        let mut inner = lock(&self.inner);
        if let Some(holder) = inner.held.get(&key) {
            return Err(HalError::Contended {
                net: key.to_string(),
                holder: holder.to_string(),
                requester: owner.to_string(),
            });
        }
        inner.held.insert(key, owner.clone());
        Ok(Pin {
            signal,
            owner: owner.clone(),
            table: Arc::downgrade(&self.inner),
            driven: AtomicBool::new(false),
        })
    }

    /// The owner holding a physical net.
    ///
    /// ```
    /// use qsi_hal::{PhysicalKey, ResourceTable};
    /// assert!(ResourceTable::new().holder(&PhysicalKey("net:PA3".into())).is_none());
    /// ```
    pub fn holder(&self, key: &PhysicalKey) -> Option<Owner> {
        lock(&self.inner).held.get(key).cloned()
    }

    /// Every held net with its owner.
    ///
    /// ```
    /// assert!(qsi_hal::ResourceTable::new().held().is_empty());
    /// ```
    pub fn held(&self) -> Vec<(PhysicalKey, Owner)> {
        lock(&self.inner)
            .held
            .iter()
            .map(|(k, o)| (k.clone(), o.clone()))
            .collect()
    }

    /// Signals whose pins were dropped while still driven. The backend
    /// releases them electrically and must call this before each
    /// operation.
    ///
    /// ```
    /// assert!(qsi_hal::ResourceTable::new().take_released().is_empty());
    /// ```
    pub fn take_released(&self) -> Vec<Signal> {
        std::mem::take(&mut lock(&self.inner).released)
    }

    /// True when `pin` was claimed from this table.
    ///
    /// ```
    /// use qsi_hal::{EndpointKind, ResourceTable, Signal, SignalName};
    /// let s = Signal {
    ///     name: SignalName::Net("A".into()), endpoint: "net:A".into(),
    ///     kind: EndpointKind::Net, net: None, pad: None, lqfp: None, ball: None,
    ///     connectors: vec![], drivable: true,
    /// };
    /// let (a, b) = (ResourceTable::new(), ResourceTable::new());
    /// let pin = a.claim(&a.owner("t"), s).unwrap();
    /// assert!(a.owns(&pin));
    /// assert!(!b.owns(&pin));
    /// ```
    pub fn owns(&self, pin: &Pin) -> bool {
        pin.table
            .upgrade()
            .is_some_and(|t| Arc::ptr_eq(&t, &self.inner))
    }

    /// `Ok` when `pin` belongs to this table.
    ///
    /// # Errors
    ///
    /// [`HalError::ForeignClaim`] otherwise.
    ///
    /// ```
    /// let table = qsi_hal::ResourceTable::new();
    /// # use qsi_hal::{EndpointKind, Signal, SignalName};
    /// # let s = Signal { name: SignalName::Net("A".into()), endpoint: "net:A".into(),
    /// #     kind: EndpointKind::Net, net: None, pad: None, lqfp: None, ball: None,
    /// #     connectors: vec![], drivable: true };
    /// let pin = table.claim(&table.owner("t"), s).unwrap();
    /// assert!(table.check(&pin).is_ok());
    /// ```
    pub fn check(&self, pin: &Pin) -> Result<(), HalError> {
        if self.owns(pin) {
            Ok(())
        } else {
            Err(HalError::ForeignClaim {
                signal: pin.signal.to_string(),
            })
        }
    }
}

/// A claimed, drivable signal. Dropping it gives the net back.
#[derive(Debug)]
pub struct Pin {
    signal: Signal,
    owner: Owner,
    table: Weak<Mutex<Inner>>,
    driven: AtomicBool,
}

impl Pin {
    /// The resolved signal.
    ///
    /// ```
    /// # use qsi_hal::{EndpointKind, ResourceTable, Signal, SignalName};
    /// # let s = Signal { name: SignalName::Net("A".into()), endpoint: "net:A".into(),
    /// #     kind: EndpointKind::Net, net: None, pad: None, lqfp: None, ball: None,
    /// #     connectors: vec![], drivable: true };
    /// let table = ResourceTable::new();
    /// let pin = table.claim(&table.owner("t"), s).unwrap();
    /// assert_eq!(pin.signal().endpoint, "net:A");
    /// ```
    pub fn signal(&self) -> &Signal {
        &self.signal
    }

    /// The owner holding it.
    ///
    /// ```
    /// # use qsi_hal::{EndpointKind, ResourceTable, Signal, SignalName};
    /// # let s = Signal { name: SignalName::Net("A".into()), endpoint: "net:A".into(),
    /// #     kind: EndpointKind::Net, net: None, pad: None, lqfp: None, ball: None,
    /// #     connectors: vec![], drivable: true };
    /// let table = ResourceTable::new();
    /// let pin = table.claim(&table.owner("bus"), s).unwrap();
    /// assert_eq!(pin.owner().label(), "bus");
    /// ```
    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    /// For backends: record whether the laboratory currently drives the
    /// pin, so that a drop releases it.
    ///
    /// ```
    /// # use qsi_hal::{EndpointKind, ResourceTable, Signal, SignalName};
    /// # let s = Signal { name: SignalName::Net("A".into()), endpoint: "net:A".into(),
    /// #     kind: EndpointKind::Net, net: None, pad: None, lqfp: None, ball: None,
    /// #     connectors: vec![], drivable: true };
    /// let table = ResourceTable::new();
    /// let pin = table.claim(&table.owner("t"), s).unwrap();
    /// pin.set_driven(true);
    /// drop(pin);
    /// assert_eq!(table.take_released().len(), 1);
    /// ```
    pub fn set_driven(&self, driven: bool) {
        self.driven.store(driven, Ordering::SeqCst);
    }

    /// Whether the laboratory currently drives the pin.
    ///
    /// ```
    /// # use qsi_hal::{EndpointKind, ResourceTable, Signal, SignalName};
    /// # let s = Signal { name: SignalName::Net("A".into()), endpoint: "net:A".into(),
    /// #     kind: EndpointKind::Net, net: None, pad: None, lqfp: None, ball: None,
    /// #     connectors: vec![], drivable: true };
    /// let table = ResourceTable::new();
    /// let pin = table.claim(&table.owner("t"), s).unwrap();
    /// assert!(!pin.is_driven());
    /// ```
    pub fn is_driven(&self) -> bool {
        self.driven.load(Ordering::SeqCst)
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        let Some(table) = self.table.upgrade() else {
            return;
        };
        let mut inner = lock(&table);
        let key = self.signal.physical();
        if inner.held.get(&key) == Some(&self.owner) {
            inner.held.remove(&key);
        }
        if self.is_driven() {
            inner.released.push(self.signal.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{EndpointKind, NetName, SignalName};

    fn sig(name: SignalName, endpoint: &str, net: Option<&str>) -> Signal {
        Signal {
            name,
            endpoint: endpoint.into(),
            kind: EndpointKind::Net,
            net: net.map(|n| NetName(n.into())),
            pad: None,
            lqfp: None,
            ball: None,
            connectors: vec![],
            drivable: true,
        }
    }

    #[test]
    fn same_owner_cannot_claim_twice() {
        let table = ResourceTable::new();
        let o = table.owner("t");
        let _a = table
            .claim(&o, sig(SignalName::Net("A".into()), "net:A", Some("A")))
            .unwrap();
        assert!(matches!(
            table.claim(&o, sig(SignalName::Pad("A".into()), "net:A", Some("A"))),
            Err(HalError::Contended { .. })
        ));
    }

    #[test]
    fn different_nets_do_not_contend() {
        let table = ResourceTable::new();
        let _a = table
            .claim(
                &table.owner("a"),
                sig(SignalName::Net("A".into()), "net:A", Some("A")),
            )
            .unwrap();
        let _b = table
            .claim(
                &table.owner("b"),
                sig(SignalName::Net("B".into()), "net:B", Some("B")),
            )
            .unwrap();
        assert_eq!(table.held().len(), 2);
    }

    #[test]
    fn undriven_drop_queues_nothing() {
        let table = ResourceTable::new();
        let pin = table
            .claim(
                &table.owner("t"),
                sig(SignalName::Net("A".into()), "net:A", Some("A")),
            )
            .unwrap();
        pin.set_driven(true);
        pin.set_driven(false);
        drop(pin);
        assert!(table.take_released().is_empty());
        assert!(table.held().is_empty());
    }

    #[test]
    fn drop_after_table_is_gone_is_harmless() {
        let table = ResourceTable::new();
        let pin = table
            .claim(
                &table.owner("t"),
                sig(SignalName::Net("A".into()), "net:A", None),
            )
            .unwrap();
        pin.set_driven(true);
        drop(table);
        drop(pin);
    }
}
