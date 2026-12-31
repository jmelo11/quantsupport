//! Prelude module for convenient imports.
//!
//! Re-exports the most commonly used types so that
//! `use quantsupport::prelude::*;` brings everything into scope.

pub use crate::{
    ad::{
        compiler::compileerror::CompileError,
        execution::{
            compiledfunction::CompiledFunction, compiledkernel::CompiledKernel,
            compiledprogram::CompiledProgram, derivativeorder::DerivativeOrder, pathsums::PathSums,
        },
        expressions::graph::Graph,
        implicitderivatives::ImplicitDerivatives,
        recorded::Recorded,
        recording::{Recording, RecordingScope},
        scalar::Scalar,
    },
    core::{
        collateral::{
            DiscountPolicy, Discountable, FixedIncomeDiscountPolicy, SingleCurveCSADiscountPolicy,
        },
        elements::{
            curveelement::{
                ADCurveElement, CreditCurveElement, DiscountCurveElement, DividendCurveElement,
            },
            montecarlosimulationelement::{
                ADMonteCarloSimulationElement, MonteCarloSimulationElement,
            },
            volatilitycubelement::{ADVolatilityCubeElement, VolatilityCubeElement},
            volatilitysurfaceelement::{ADVolatilitySurfaceElement, VolatilitySurfaceElement},
        },
        evaluationresults::{
            CashflowKind, CashflowRow, CashflowsTable, EvaluationResults, SensitivityMap,
        },
        forwardmarket::{
            advanceintime::AdvanceInTime,
            configuration::{
                CurveRoll, FixingRoll, ForwardMarketConfiguration, MarketAdvancementDetails,
                VolatilityRoll,
            },
            source::ForwardMarketSource,
        },
        instrument::{AssetClass, Instrument},
        makeinstrument::MakeInstrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            constructedelementstore::{ConstructedElementStore, SharedElement},
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketrequesttypes::{
                discountrequest::DiscountRequest, fixingrequest::FixingRequest,
                forwardraterequest::ForwardRateRequest, fxrequest::FXRequest,
                pathdependentrequest::PathDependentRequest, spotrequest::SpotRequest,
            },
            marketsnapshot::MarketSnapshot,
            marketsnapshotstore::MarketSnapshotStore,
            marketview::MarketView,
            riskcontext::{RiskContext, ZeroRateRisk},
            snapshotselector::{SnapshotSelectionRule, SnapshotSelector},
        },
        pillars::Pillars,
        portfolio::{
            cashflowaggregation::{
                CashflowAggregator, CouponDetails, GrossCashflowAggregator, NetCashflowAggregator,
            },
            makeportfolioaccumulator::MakePortfolioAccumulator,
            tradeportfolio::{
                summarize_cashflows, Portfolio, PortfolioAccumulator, PortfolioCashflowForecast,
            },
        },
        pricer::Pricer,
        pricerconfiguration::{
            FourierGridConfiguration, InstrumentType, PricerConfiguration, PricerImplementation,
            PricingModelConfiguration, TimeGridConfiguration,
        },
        pricerstate::PricerState,
        pricingcontext::PricingContext,
        request::{
            HandleAccruedAmount, HandleCashflows, HandleFairRate, HandleModifiedDuration,
            HandleSensitivities, HandleValue, HandleYieldToMaturity, LegsProvider, Request,
        },
        trade::{Side, Trade},
    },
    currencies::{currency::Currency, currencydetails::CurrencyDetails},
    indices::{
        fxpair::FXPair,
        marketindex::{MarketIndex, MarketIndexDetails},
        quotetype::QuoteType,
        rateindex::{RateIndexDetails, SwapConventions},
    },
    instruments::{
        cashflows::{
            cashflow::{Cashflow, SimpleCashflow},
            cashflowtype::CashflowType,
            coupons::{LinearCoupon, NonLinearCoupon},
            fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon,
            leg::Leg,
            makeleg::{MakeLeg, PaymentStructure, RateType},
        },
        credit::creditdefaultswap::{CDSTrade, CreditDefaultSwap},
        credit::makecreditdefaultswap::MakeCreditDefaultSwap,
        equity::{
            equityeuropeanoption::{
                EquityEuropeanOption, EquityEuropeanOptionTrade, EuroOptionType,
            },
            equityforward::{EquityForward, EquityForwardTrade},
            futures::{Futures, FuturesTrade},
            makeequityeuropeanoption::MakeEquityEuropeanOption,
            makeequityforward::MakeEquityForward,
            makefutures::MakeFutures,
        },
        fixedincome::{
            bondpricinganchor::BondPricingAnchor,
            bondterms::BondTerms,
            callschedule::CallScheduleEntry,
            fixedratebond::{FixedRateBond, FixedRateBondTrade},
            fixedratedeposit::{FixedRateDeposit, FixedRateDepositTrade},
            floatingratenote::{FloatingRateNote, FloatingRateNoteTrade},
            loan::{Loan, LoanTrade},
            loanrepaymentstructure::LoanRepaymentStructure,
            makefixedratebond::MakeFixedRateBond,
            makefixedratedeposit::MakeFixedRateDeposit,
            makefloatingratenote::MakeFloatingRateNote,
            makeloan::MakeLoan,
            makesteppedcouponbond::MakeSteppedCouponBond,
            steppedcouponbond::{SteppedCouponBond, SteppedCouponBondTrade},
        },
        fx::{
            fxeuropeanoption::{FXEuropeanOption, FXEuropeanOptionTrade},
            fxforward::{FXForward, FXForwardSettlement, FXForwardTrade},
            makefxeuropeanoption::MakeFXEuropeanOption,
            makefxforward::MakeFXForward,
        },
        rates::{
            basisswap::{BasisSwap, BasisSwapTrade},
            capfloor::{CapFloor, CapFloorTrade, CapFloorType},
            capletfloorlet::{CapletFloorlet, CapletFloorletTrade, CapletFloorletType},
            europeanswaption::{EuropeanSwaption, EuropeanSwaptionTrade, SwaptionType},
            fixfloatcrosscurrencyswap::{
                FixFloatCrossCurrencySwap, FixFloatCrossCurrencySwapTrade,
            },
            floatfloatcrosscurrencyswap::{
                FloatFloatCrossCurrencySwap, FloatFloatCrossCurrencySwapTrade,
            },
            makebasisswap::MakeBasisSwap,
            makecapfloor::MakeCapFloor,
            makecapletfloorlet::MakeCapletFloorlet,
            makeeuropeanswaption::MakeSwaption,
            makefixfloatcrosscurrencyswap::MakeFixFloatCrossCurrencySwap,
            makefloatfloatcrosscurrencyswap::MakeFloatFloatCrossCurrencySwap,
            makeovernightindexswap::MakeOvernightIndexSwap,
            makeratefutures::MakeRateFutures,
            makeswap::MakeSwap,
            oisconventions::{
                OISConventions, OISPillar, OvernightAveraging, OvernightCouponConventions,
            },
            overnightindexswap::{OvernightIndexSwap, OvernightIndexSwapTrade},
            ratefutures::{RateFutures, RateFuturesTrade},
            swap::{Swap, SwapTrade},
        },
    },
    math::{
        fft::{fft, Complex},
        ifft::ifft,
        interpolation::{
            extrapolation::ExtrapolationPolicy,
            interpolator::{Interpolate, Interpolator, StaticInterpolate},
        },
        probability::{
            normcdf::{norm_cdf, NormCDF},
            normpdf::norm_pdf,
        },
        random::{fill_std_normal, std_normal},
        solvers::{bisection::Bisection, newtonraphson::NewtonRaphson},
    },
    models::{
        brownianmotion::brownianmotionmodel::BrownianMotion,
        hullwhite::{
            hullwhitecalibration::{
                HullWhiteCalibrationQuality, HullWhiteCalibrationRecord,
                HullWhiteTimeDependentVolatility,
            },
            hullwhitemodel::HullWhite,
        },
        lgm::{
            lgmcomponents::{LGMEquityModel, LGMFXModel, LGMRateModel},
            lgmmarketmodel::LGMMarketModel,
        },
        modelconfiguration::{
            GaussianRateModelParameters, GaussianRateParameterSource, LognormalModelParameters,
            LognormalParameterSource, ModelConfiguration, ParameterSource, SimulationConfiguration,
        },
        pathgeneratormodel::PathGeneratorModel,
        prepaymentmodel::PrepaymentModel,
        prepaymentmodelconfiguration::PrepaymentModelConfiguration,
        prepaymentmodelstate::PrepaymentModelState,
        utils::black_call_scalar,
    },
    pricers::{
        cashflows::discountedcashflowpricer::DiscountedCashflowPricer,
        credit::cdspricer::CDSPricer,
        equity::{
            blackeuropeanoptionpricer::BlackEuropeanOptionPricer,
            blackmceuropeanoptionpricer::BlackMCEuropeanOptionPricer,
        },
        fixedincome::{
            backwardfourierevolutionbondpricer::BackwardFourierEvolutionBondPricer,
            bondpricer::BondPricer, loanpricer::LoanPricer,
            treebasedbondpricer::TreeBasedBondPricer,
        },
        fx::{fxeuropeanoptionpricer::FXEuropeanOptionPricer, fxforwardpricer::FXForwardPricer},
        portfoliopricer::PortfolioPricer,
        rates::{
            closedformblackcapletpricer::ClosedFormBlackCapletPricer,
            closedformblackcappricer::ClosedFormBlackCapPricer,
            closedformhullwhitecapletpricer::ClosedFormHullWhiteCapletPricer,
            closedformhullwhitecappricer::ClosedFormHullWhiteCapPricer,
            closedformhullwhiteswaptionpricer::ClosedFormHullWhiteSwaptionPricer,
            ratefuturespricer::RateFuturesPricer,
        },
    },
    quotes::{
        fixingstore::FixingStore,
        fxstore::{FXRateRecord, FXStore},
        quote::{
            BondCalibrationStrategy, FXForwardCalibrationStrategy, Level, Quote, QuoteDetails,
            QuoteInstrument, QuoteLevels,
        },
        quoteselector::QuoteSelector,
        quotestore::{QuoteRecord, QuoteStore, QuoteStoreRecords},
        scenario::{Scenario, ScenarioType, Shock},
    },
    rates::{
        bootstrapping::{
            bootstrapdiscountpolicy::BootstrapDiscountPolicy,
            creditcurvebootstrapper::CreditCurveBootstrapper,
            creditcurveconfiguration::CreditCurveConfiguration,
            curveconfiguration::CurveConfiguration, multicurvebootstrapper::MultiCurveBootstrapper,
            quotedcurve::QuotedCurve,
        },
        compounding::Compounding,
        interestrate::{InterestRate, RateDefinition},
        yieldtermstructure::{
            discounttermstructure::DiscountTermStructure,
            flatforwardtermstructure::FlatForwardTermStructure,
            interestratestermstructure::InterestRatesTermStructure,
            tenorbasedzeroratetermstructure::TenorBasedZeroRateTermStructure,
            zeroratetermstructure::ZeroRateTermStructure,
        },
    },
    scripting::{
        data::simulationdata::NumericType,
        makescriptedproduct::MakeScriptedProduct,
        nodes::event::{CodedEvent, Event, EventStream},
        product::ScriptedProduct,
        request::SimulationDataRequest,
        runtime::{
            ExpectedCashflow, ParallelScriptEvaluation, ScriptEngine, ScriptModelCallback,
            ScriptModelSetup,
        },
        visitors::evaluator::Value as ScriptValue,
    },
    simulations::{
        generatedsimulation::GeneratedMonteCarloSimulation,
        montecarlosimulation::MonteCarloSimulation, simulationbuilder::SimulationBuilder,
    },
    time::{
        calendar::Calendar,
        calendars::traits::{ImplCalendar, IsCalendar},
        date::{Date, NaiveDateExt},
        datetime::DateTime,
        daycounter::DayCounter,
        enums::{
            BusinessDayConvention, DateGenerationRule, Frequency, IMMMonth, Month, TimeUnit,
            Weekday,
        },
        imm::IMM,
        period::Period,
        schedule::{MakeSchedule, Schedule},
    },
    utils::errors::{QSError, Result},
    utils::plot::Plot,
    volatility::{
        calibration::{
            blacktermvolatility::bootstrap_black_term_volatility,
            modelcalibration::{
                CalibrationBasket, CalibrationSource, ModelCalibrationConfiguration,
            },
        },
        cubes::{
            interpolatedvolatilitycube::InterpolatedVolatilityCube, volatilitycube::VolatilityCube,
            volatilitycubebuilder::VolatilityCubeBuilder,
            volatilitycubeconfiguration::VolatilityCubeConfiguration,
        },
        surfaces::{
            interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            orientedfxvolsurface::OrientedFXVolSurface, volatilitysurface::VolatilitySurface,
            volatilitysurfacebuilder::VolatilitySurfaceBuilder,
            volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
        },
        volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
        volatilitysource::{
            ConstantVolatility, CubeTermVolatility, PiecewiseConstantVolatility,
            SurfaceTermVolatility, TimeDependentVolatility, VolatilitySourceConfiguration,
        },
    },
    xva::{
        aggregation::{
            aggregator::{AggregatorBundle, XVAAggregator, XVAAggregatorFactory},
            credit::{CVAAggregator, CVAFactory, CreditCurveCVAFactory, DVAAggregator, DVAFactory},
            funding::{FVAAggregator, FVAFactory, FundingCurveFVAFactory},
        },
        claims::{
            claimevaluationstrategy::{ClaimEvaluationStrategy, PathAggregator},
            contingentclaim::{ContingentClaim, PartialFixing},
            makecontingentclaim::{IntoContingentClaims, MakeContingentClaim},
        },
        engine::{
            configuration::{FXModelConfig, LGMModelConfig, XVAEngineConfig},
            xvaengine::{CDSSpreadSensitivity, XVAEngine},
        },
        netting::{csa::CSATerms, nettingset::NettingSet},
        processors::{
            claimcompressionpreprocessor::ClaimCompressionPreprocessor,
            claimpreprocessor::ClaimPreprocessor,
            exposureevaluator::{ExposureEvaluator, ExposureResult, NPVCube, XVAValue},
            fixingpreprocessor::FixingPreprocessor,
            marketmodel::{MarketModel, SimulationResponse},
            preprocessorexecutor::{PreprocessorExecutor, SimulationRequest},
        },
    },
};

// Settlement calendars and their combination rule.
pub use crate::time::calendars::{
    japan::Japan,
    jointcalendar::{JointCalendar, JointCalendarRule},
    unitedkingdom::UnitedKingdom,
};

pub use crate::pricers::equity::equityforwardpricer::EquityForwardPricer;

// Additional market calendars.
pub use crate::time::calendars::{
    australia::Australia,
    canada::Canada,
    chile::{Chile, Market as ChileMarket},
    china::China,
    denmark::Denmark,
    newzealand::NewZealand,
    norway::Norway,
    southafrica::SouthAfrica,
    southkorea::SouthKorea,
    sweden::Sweden,
    switzerland::Switzerland,
};
